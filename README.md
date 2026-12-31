# Typhoon

**Pythonic readability with brace blocks, Go/Nim's semantics, a self-hosted compiler, one self-contained binary out.**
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

The compiler is written in Typhoon, in [`compiler/`](compiler/), and builds
itself ([Self-hosting](#self-hosting-bootstrap)). The runtime that is linked
into every program is written in Rust, in [`crates/runtime`](crates/runtime/).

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
across module boundaries. It runs as part of the test suite.

## Website

<https://typhoon.kilerd.me> presents the language and its examples, to read and
to copy; <https://kilerd.github.io/typhoon/> is the same page on GitHub Pages. It
is static: `web/build.sh` puts the page, its style sheet and script, and the
sources in `examples/` together, and nothing is compiled or run in the browser.

[`site/server.ty`](site/server.ty) serves it with Typhoon itself: the files that
`web/build.sh` writes, `/healthz`, and read-only JSON APIs over the examples
(`/api/examples`, `/api/examples/<name>`, `/api/version`), on the
single-threaded event loop of `std.http`. The page asks `/api/examples` for its
examples and falls back to the static `examples/index.json`, so the same build
also works on a static host. With a compiler (see [Building](#building)):

```sh
bash web/build.sh
target/release/typhoon run site/server.ty     # http://localhost:8080/
```

It listens on `$PORT`, 8080 by default. The [`Dockerfile`](Dockerfile) compiles
it with the released compiler that the bootstrap starts from, too, and packages
it as a distroless image of about 17.2 MB that runs as a non-root user on a
read-only root file system:

```sh
docker build --build-arg GIT_SHA="$(git rev-parse HEAD)" -t typhoon-site .
docker run --rm -p 8080:8080 typhoon-site
```

The Dockerfile builds natively on `linux/amd64` and `linux/arm64`; the seed in
[`.github/bootstrap-seed.json`](.github/bootstrap-seed.json) is pinned for both.
Docker's Buildx picks the archive that matches `--platform`.

## WebAssembly

**Maintenance paused.** The WebAssembly backend (`--target wasm`) and the browser
playground were part of the Rust compiler that `v0.1.0` was built with. That
compiler is gone from the repository, and the self-hosted one has a native
backend only: `--target wasm` is a usage error. Both may come back later, on top
of the self-hosted compiler; the sources of `v0.1.0` have the last version of
them, and `docs/DESIGN.md` §6.2.1 says what is kept for that.

## Status

Typhoon is under active development and is **not usable yet**. Progress is
tracked by milestone; each one has a measurable exit criterion
(`docs/DESIGN.md` §8).

| Milestone | Scope | Exit criterion | Status |
|---|---|---|---|
| **M0** Reset | Workspace skeleton, toolchain, runtime + Boehm GC linkage, golden test harness | `hello.ty` compiles and runs in CI | **Done** |
| **M1** Numeric core | lexer/parser, `fn`, `int`/`float`/`bool`, operators, `if`/`while`/`for range`, recursion, `print`, type checking | fib / nbody / mandelbrot / spectral-norm ≤ 1.0x Go | **Done** — `fib` 0.82x, `nbody` 0.68x, `mandelbrot` 0.99x and `spectral-norm` 0.81x all meet the target. `loops` sits at 1.04x and is accepted as an LLVM-vs-`gc` codegen gap rather than a defect: `clang -O2` on the identical C loop is no faster than the emitted IR |
| **M2** Data | `struct` / `impl` (`class` before RFC-0001), `str`, `list<T>`, `tuple`, `for-in`, Boehm GC in anger | binary-trees ≤ 2.0x, fannkuch ≤ 1.0x | **Done** — `binary_trees` 1.06x (target ≤ 2.0x) and `fannkuch` 0.99x. Includes an early slice of M3's `T \| None`: a struct reference may be written `C \| None` and is narrowed by `is None` |
| **W1** WebAssembly backend | HIR → wasm (`codegen-wasm`), shared runtime, CLI `--target wasm`, browser playground | Every golden case that both backends compile matches native output byte for byte under `wasmtime`; native-only cases assert compile-time rejection via `# wasm: error` | **Done** with the Rust compiler, **paused** since `v0.1.0` ([WebAssembly](#webassembly)) |
| **M3** Generics & inference | Monomorphised generics, `dict`/`set`, comprehensions, `T \| None`, comparison chains, nominal traits and operator overloading | k-nucleotide ≤ 1.5x | **Done** — `k_nucleotide` 0.91x–1.07x across runs, with output byte-identical to Go's |
| **M4** Errors & modules | `Result<T, E>` + `?` ([RFC-0004](docs/rfcs/0004-error-handling.md)), modules and `import` ([RFC-0005](docs/rfcs/0005-modules-and-imports.md)), standard library I/O `std.env` / `std.io` / `std.fs` ([RFC-0006](docs/rfcs/0006-standard-library-io.md)), C FFI ([RFC-0007](docs/rfcs/0007-c-ffi.md)), string runtime optimization | fasta / k-nucleotide ≤ 1.0x | **Done** — `k_nucleotide` 0.65x and `fasta` 0.88x (interleaved `--runs 9`, byte-identical output to Go) |
| **H1** Runtime services | `bytes` and growable buffers ([RFC-0009](docs/rfcs/0009-bytes-and-buffers.md)), service stdlib ([RFC-0010](docs/rfcs/0010-standard-library-services.md): stderr/`flush`, `exit`, env, time, signals, file writes, directories, file-type queries), compound assignment `+=` ([RFC-0011](docs/rfcs/0011-compound-assignment.md)) | Golden coverage for `bytes`, service stdlib, and `+=`; long-running output visible within 1 s | **Done** |
| **H2** Networking & HTTP | Source-written stdlib module packaging and loading ([RFC-0012](docs/rfcs/0012-source-std-modules.md)), native TCP and `poll` event loop (`std.net`), HTTP/1.1 server, static files, and JSON writer (`std.http`, `std.json`) (via RFCs) | Source stdlib modules package and load; native HTTP server passes robustness tests (400/404/405/431, path traversal, slow-client isolation, 30 s idle timeout) | **Done** |
| **H3** Website launch | Website server (static page, `/healthz`, read-only JSON APIs, access logs), distroless Docker image and CI build, load and soak tests | Distroless image ≤ 40 MB, `/healthz` 200 within 1 s, graceful stop ≤ 2 s; 1-core 50-concurrency `/healthz` ≥ 3,000 rps (p99 ≤ 20 ms) and 50 KB static ≥ 1,000 rps (p99 ≤ 50 ms) with 0 errors; 1 h soak RSS flat and ≤ 64 MB; end-to-end check over the public internet passes | **Done** — live at <https://typhoon.kilerd.me>. Distroless image ~17.2 MB uncompressed; measured when the milestone closed: `/healthz` returns 200 at p99 ~0.21 s after start; all 120 SIGTERM stops exit 0 within 2 s (max 0.94 s). 1-core 50-concurrency 30 s: `/healthz` 73,685 rps (p99 0.88 ms) and 50 KB static 44,253 rps (p99 1.47 ms) with 0 errors. 1 h soak RSS flat at ~7 MB |
| **B1** Self-hosting prerequisites | Tagged `union` & pure `enum` + `match` ([RFC-0008](docs/rfcs/0008-enums-and-match.md), [RFC-0018](docs/rfcs/0018-tagged-unions-and-pure-enums.md)), `std.process` ([RFC-0017](docs/rfcs/0017-std-process.md)), compile-time reflection ([RFC-0016](docs/rfcs/0016-compile-time-reflection.md)); module-layout trial for `sema`; `clang -O2` compile-time benchmark at ~30k LOC | Golden coverage for `union`/`enum` + `match`, `std.process`, and compile-time reflection; `sema` layout decided; ~30k LOC `clang -O2` time and memory measured | **Done** — RFC-0008, RFC-0016, RFC-0017 and RFC-0018 are implemented. Splitting `sema` over many modules through extension traits works without a new module system. Measured once during B1, on x86-64 Linux: `clang -O2` took about 4.1 s, with a peak of about 171 MiB RSS, on a generated program of 30,291 lines, which is not in the repository |
| **B2** Frontend port | Port `lexer`, `parser`, and `ast` to Typhoon; canonical token/AST dump differential testing | Canonical token and AST dumps match the Rust compiler on all golden sources | **Done** — token and AST dumps are byte-identical to the Rust compiler's for all 1,037 `.ty` files in the repository at the time, those with errors included |
| **B3** Sema port | Port `loader` and `sema` to Typhoon; canonical HIR dump and diagnostic differential testing | Canonical HIR dumps match the Rust compiler and all fail-case diagnostic substrings match | **Done** — `dump-hir` gives the same exit code, stdout and stderr as the Rust compiler, byte for byte, for each of the 960 `.ty` files under `tests/` and `examples/` at the time, rejected ones included |
| **B4** Backend & driver | Port native `codegen`, `diag`, `driver`, and `cli` to Typhoon (runtime stays in Rust; excludes wasm/playground); external-compiler golden mode | Stage1 passes all native golden tests | **Done** — [`compiler/`](compiler/) is a complete native compiler, and stage1 passes the whole native golden suite: 898 tests when B5 closed, 884 programs and 14 checks of the harness itself |
| **B5** Self-hosting closure | Stage0 → stage1 → stage2 → stage3 bootstrap pipeline, CI integration, documentation | Stage2 and stage3 `emit-ir` match byte for byte (and Linux CI binaries match byte for byte); stage2 passes all native golden tests; CI runs stage0 → stage3 | **Done** — the `bootstrap` job runs stage0 → stage3 on Linux for every pull request. It requires that stage1, stage2 and stage3 emit byte-identical IR for the compiler itself (as did stage0, then the Rust compiler, when this milestone closed), that stage2 and stage3 are byte-identical executables, and that stage1 and stage2 each pass the whole native golden suite (898 tests when this milestone closed); it also reports whether stage1 and stage2 are the same executable |
| M5 Performance & UX | Escape analysis, GC replacement study, JIT `run`, diagnostics, formatter, language server | binary-trees ≤ 1.0x | **In progress** — `binary_trees` is at 0.38x to 0.71x on x86-64, depending on the machine, and 0.57x on arm64 Linux ([`bench/README.md`](bench/README.md#self-hosted-results)); `typhoon fmt`, diagnostics in colour and a language server (`typhoon lsp`) are in. Escape analysis and JIT `run` are not |
| M6 Concurrency | Model undecided | TBD | Not started |

The whole pipeline is in place for the language up to B1; B2–B5 ported the
compiler from Rust to Typhoon and added nothing to the language. It runs `lexer`
→ `parser` → `sema` (name resolution, type checking, definite assignment,
`is None` / `is Ok` / `is Err` narrowing) → `codegen` (textual LLVM IR) →
`clang -O2` → native binary. On top of M1's numeric core — `int`, `float`,
`bool`, functions with default and keyword arguments, top-level `const`
constants, `if`/`while`/`for range`, recursion, f-strings — M2 adds:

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
  path, and discarding a `Result` is a compile error.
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
* A program is still one `.ll` file and one `clang` run; items of other
  modules get `$`-qualified symbols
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
* **Guards, expression arms, `if let` and `while let`**
  ([RFC-0019](docs/rfcs/0019-pattern-matching-ergonomics.md)): an arm may have a
  condition, and may be an expression that ends with `,`. `if let` and
  `while let` run a block when a value matches a pattern:

  ```typhoon
  union Token {
      Int(int)
      Ident(str)
      End
  }

  fn describe(tok: Token, keywords: list<str>) -> str {
      match tok {
          Token.Int(n) if n < 0 => "negative",
          Token.Int(_) => "number",
          Token.Ident(name) if name in keywords => f"keyword {name}",
          Token.Ident(name) => name,
          Token.End => { "end" }
      }
  }

  fn main() {
      if let Ok(n) = int.parse("42") {
          print(describe(Token.Int(n), []));
      } else {
          print("not a number");
      }
  }
  ```

  A guard may be `False`, so an arm with one covers no case. `=> {` always
  starts a block: a `dict` or a `set` there is written `({ ... })`. A pattern
  that always matches is an error in `if let`, and `x is not None` stays the test
  for a `T | None`.
* **Compile-time reflection** ([RFC-0016](docs/rfcs/0016-compile-time-reflection.md)):
  `const if`, `const for`, `const match` and `const build` inspect types and
  build values field by field; all of it is expanded before code generation.
* **More of the standard library**: standard error, exit codes, time, signals
  and directories ([RFC-0010](docs/rfcs/0010-standard-library-services.md)),
  non-blocking TCP in `std.net` ([RFC-0013](docs/rfcs/0013-std-net.md)),
  `std.json` and `std.http` ([RFC-0014](docs/rfcs/0014-std-json-http.md)), and
  subprocesses in `std.process` ([RFC-0017](docs/rfcs/0017-std-process.md)).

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
emits, and links Boehm GC and its own runtime into every binary. `clang` and
Boehm GC must be installed, and Rust to build the runtime:

```sh
# macOS
brew install llvm bdw-gc go        # go is only used for the benchmark baselines

# Debian / Ubuntu
sudo apt-get install -y clang llvm libgc-dev golang-go
```

A [release](https://github.com/Kilerd/typhoon/releases) has the compiler as one
executable, for Linux on x86-64 and arm64 and macOS on Apple silicon; `v0.2.0`
is the first release with all three. The compiler needs the runtime library,
built from the source of the same release with
`cargo build --release --locked -p typhoon-runtime`; `TYPHOON_RUNTIME_LIB` tells
where that is.

To build the compiler from this source tree, start from the released one, which
the script downloads (see [Self-hosting](#self-hosting-bootstrap)), with Python
3.9 or later:

```sh
cargo build --release --locked -p typhoon-runtime
python3 .github/scripts/bootstrap.py --seed --skip-golden
cp /tmp/typhoon-bootstrap/stage2 target/release/typhoon
```

There it finds `target/release/libtyphoon_runtime.a` next to itself. Without
`--skip-golden` the script runs the three native test suites as well; the unit
tests of the Rust workspace are run apart from it ([Tests](#tests)).

## Using the CLI

```sh
typhoon build   main.ty [-o OUT] [-O 0..3] [--emit-ir] [--keep-temps]
typhoon run     main.ty [-O 0..3] [-- ARGS...]
typhoon emit-ir main.ty [-o OUT]
typhoon check   main.ty
typhoon fmt     [--check | --stdout] PATH... (or `-` to format stdin)
typhoon lsp
```

Each of them but `lsp` also takes `--color auto|always|never`, before or after the
name of the command ([Colour](#colour)).

| Command | Does |
|---|---|
| `build` | Compiles to a native executable (defaults to the source file's stem) |
| `run` | Compiles to a temporary directory, runs it, and propagates its exit code |
| `emit-ir` | Stops after codegen and prints the textual LLVM IR (`docs/DESIGN.md` §6.3) |
| `check` | Runs the frontend only; prints diagnostics and produces no binary |
| `fmt` | Formats Typhoon source in place; `--check` reports files that would change; `--stdout` prints the formatted text to stdout; `-` reads stdin |
| `lsp` | Serves an editor over stdin and stdout: diagnostics while you type, formatting, what can be written at the cursor, what a name is, where it is declared and used, a new name for it, and the outline of a file ([Editors](#editors)) |

The file given is the program's entry file: every module it imports is
loaded from that file's directory (`import geo.shapes` reads
`geo/shapes.ty`), and its `fn main()` is the entry point. Any module can be
compiled as an entry file on its own; its own `main` then runs.

`fmt` accepts one or more files or directories, or the single argument
`-` to read Typhoon source from stdin. Directories are walked
recursively; hidden entries, `target/` and any entry that is a symbolic
link are skipped, and the walker resolves every path one component at a
time with `O_NOFOLLOW` so an intermediate link (`alias/x.ty`, a trailing
slash on a directory link, `alias/.`) is refused along with the file or
directory it names. Explicit paths may use any name — the `.ty` filter
applies only to directory discovery; when a user names a file directly,
its extension is not checked. Rewrites happen through a same-directory
`0o600` staging regular file created by one `openat(O_RDWR | O_CREAT |
O_EXCL | O_NOFOLLOW | O_CLOEXEC)` call; a second read-only `pin_fd`
is opened immediately and kept across the whole write/verify/publish
pipeline so the kernel holds the staging inode's reference count
≥ 1 — a racer cannot free or reuse that `(dev, ino)` under us even
after the explicit `close` of the write fd. The formatter writes the
new bytes, reads them back at `0o600`, reverifies the source against
its locked baseline tuple (`dev, ino, uid, gid, mode, nlink, size,
mtime_ns, ctime_ns`), restores the original `(uid, gid, mode)`,
re-stats both staging file and source, then publishes with `renameat`
— a successful rename consumes the staging entry atomically. A file
whose output matches its current bytes is left untouched (its mtime
is preserved). Once creation captures a staging identity, every
error path runs a single cleanup pass that compares the staging
entry's `(dev, ino)` against the captured identity and refuses to
unlink anything that no longer matches (a racer-substituted entry
stays in place and is surfaced as a chained `cleanup skipped:`
reason in the returned error). If the initial post-create `fstat`
fails before any `(dev, ino)` is captured, the staging entry is
left on disk under its visible name and surfaced as
`staging file retained: identity could not be verified (<name>)`.
The formatter
refuses to replace a read-only source file, a file with more than one
hard link, a file carrying an extended ACL, a file with
`setuid`/`setgid`/sticky bits set, and any path whose contents or
identity changed between the snapshot and the final verification.
Concurrent-mutation detection is best-effort — POSIX offers no atomic
read-verify-and-rename primitive, so a racer that slips between the
final `fstatat` and the `renameat` is still possible; the pre-rename
verification narrows the window to a few syscalls but cannot make it
zero. Stdout writes to a broken pipe follow the standard-stream
policy: the process is ended by `SIGPIPE` (exit `141`), matching every
other Typhoon subcommand.

`--check` and `--stdout` are **always** mutually exclusive, including
when the sole argument is `-`: `fmt --check --stdout` is a usage error
on every input. `fmt --stdout -` is a legal alias for `fmt -` (both
format the stdin payload and print to stdout); `fmt --check -` is a
usage error because `--check` has no path to report. `-` is always
the **sole** `PATH` argument when used: mixing it with any other path
is a usage error (use `./-` to name a file literally called `-`).
`--stdout` takes exactly one input file (or `-`) and writes the
formatted bytes to stdout; passing a directory or more than one path
to `--stdout` is a usage error. A file that fails to parse is reported
on stderr and left untouched. A `--check` run aborts on the first I/O
or parse failure during the walk and prints its report only once
**every** input has been processed successfully: any failure discards
the in-progress list so the final report is either empty or complete.

A mid-write stdout failure cannot be undone; the already-written bytes
are left for the next writer in the pipeline. `run` passes the child
program's exit code through verbatim; a child killed by signal `N`
leaves `typhoon run` with exit `128 + N`, matching the shell
convention.

Exit codes depend on the subcommand:

| Subcommand | 0 | 1 | 2 |
|---|---|---|---|
| `build` / `run` / `check` / `emit-ir` | compile / run succeeded | compile or link error (diagnostics on stderr) | usage error — including an entry file that cannot be read |
| `fmt` | every file was already canonical (or `--check` found none to rewrite); for a write it succeeded | a parse / I/O / permission / symbolic-link error, or `--check` found a file that would change (the list is printed to stdout) | usage error — unknown flag, `--check` and `--stdout` used together, `-` mixed with other paths, a non-UTF-8 path argument |
| `lsp` | the client asked for a shutdown, or closed stdin between two messages | `exit` without a shutdown, a broken message, or a pipe that nobody reads | usage error |

### Editors

`typhoon lsp` is a language server for any editor that speaks the Language Server
Protocol. It checks what is in the editor, saved or not, with the same rules as
`typhoon check`, and formats like `typhoon fmt`. While you type it offers the names that
can come next: the members of a value or a module, what is in scope, and what there is to
import. It also shows the declaration of the name under the cursor, with its type and the
comment above it, goes to it, finds every use of it and gives it another name, and lists
what is in a file. The editor starts it; there is nothing to install besides the compiler.

A file is checked on its own, and needs no `main` then. Its imports are looked for
in its directory and in those above it, up to the folder that is open. To have a
whole program checked, list its entry file under `entries`, relative to that folder.
That is needed when a file calls methods that another module gives to a type and does
not import that module: on its own, such a file is reported not to have them.

Uses are looked for in the programs of all `entries` and in the files that are open,
and nowhere else, so list every program of the folder. Renaming changes all of them or
nothing: the server checks each program with the new name as well, and refuses, with the
reason, when one of them would mean something else, when it cannot tell what a place
means, or when a file cannot be written. Comments and strings stay as they are.

What can be written is offered while the program has mistakes as well. After the `.`
of a value there is nothing if the function has another syntax error before the
cursor, or if the value is of a type parameter without a bound. All other questions
about names have no answer while the program has a syntax error or an import that is
not found. The sources of the standard library are inside the compiler, so only an
editor that supports `workspace/textDocumentContent` (LSP 3.18) can go to them; every
editor can show what their names are.

Neovim 0.11 or later, in `init.lua`:

```lua
vim.filetype.add({ extension = { ty = "typhoon" } })
vim.lsp.config("typhoon", {
  cmd = { "typhoon", "lsp" },
  filetypes = { "typhoon" },
  root_markers = { ".git" },
  init_options = { entries = { "main.ty" } },
})
vim.lsp.enable("typhoon")
-- The names after a `.` come up by themselves, and all others with CTRL-X CTRL-O. CTRL-N
-- goes to the next one, and CTRL-Y takes it.
vim.o.completeopt = "menuone,noselect,popup"
vim.api.nvim_create_autocmd("LspAttach", {
  callback = function(args)
    vim.lsp.completion.enable(true, args.data.client_id, args.buf, { autotrigger = true })
  end,
})
```

Helix, in `languages.toml`:

```toml
[language-server.typhoon]
command = "typhoon"
args = ["lsp"]
config = { entries = ["main.ty"] }

[[language]]
name = "typhoon"
scope = "source.typhoon"
file-types = ["ty"]
comment-token = "#"
indent = { tab-width = 4, unit = "    " }
language-servers = ["typhoon"]
```

VS Code has an official extension, [`editors/vscode`](editors/vscode/), with all of the above
and highlighting. It is not in the Marketplace, so build the package from source, with Node 22
or later, and install it:

```sh
cd editors/vscode
npm ci --ignore-scripts
npm run compile
npx vsce package
code --install-extension typhoon-0.1.0.vsix
```

It needs VS Code 1.91 or later, on Linux or macOS, and starts the `typhoon` in `PATH` or the
one that `typhoon.server.path` names. The entry files go into the settings of the workspace,
`.vscode/settings.json`:

```json
{ "typhoon.entries": ["main.ty"] }
```

As the settings of a workspace can name a program to run, the extension stays off, highlighting
included, until you trust the workspace.

Only messages go to stdout; logs go to stderr, which the editor has to keep apart
(no `2>&1`). They never contain the text of a document. With
`TYPHOON_LSP_LOG=debug`, every message, every check and every step of a request is
logged, with the directory in which the imports of a file are looked for.

[`docs/lsp.md`](docs/lsp.md) (in Chinese, like the design) has the details: what is
checked when, how links are treated, what is not formatted, when nothing is offered, which
names have no answer, when a rename is refused, and how large a program may be.

### Colour

Diagnostics are in colour when stderr is a terminal, and plain text everywhere
else. What decides, first to last:

1. `--color=always` or `--color=never`, whatever the environment says;
2. `NO_COLOR`, set and not empty: no colour (<https://no-color.org>);
3. `CLICOLOR_FORCE`, set and neither empty nor `0`: colour, on a pipe as well;
4. `TERM=dumb`: no colour;
5. whether stderr is a terminal.

`--color=auto`, the default, stands for steps 2 to 5. Colour only adds escape
sequences: without them, the text is the plain one byte for byte. An ESC character
in what a diagnostic quotes, such as a file name or the source, is shown as `␛` in
both, so that it cannot inject ANSI escape sequences. Messages that are not about
a place in the source, such as a wrong command line or what `clang` prints, get no
colour from the compiler.

### Memory

The compiler does not limit its memory, and some short programs take much of it:
a chain of 23 generic functions that each pass on a pair of their argument takes
almost 1 GB, and every further one doubles that. Set a limit from outside, such
as `ulimit -v`, for programs you do not trust (`docs/DESIGN.md` §6.4).

## Environment variables

The compiler locates its external pieces automatically; every lookup can be
overridden.

| Variable | Overrides | Default |
|---|---|---|
| `TYPHOON_CLANG` | The `clang` used to optimise and link | `clang` from `PATH` |
| `TYPHOON_RUNTIME_LIB` | Path of `libtyphoon_runtime.a` | Searched next to the running executable and one directory up, then in `target/release/` and `target/debug/` of the working directory |
| `TYPHOON_GC_LIB` | Path of `libgc.a`, the static library of Boehm GC, or of the directory that holds it. It comes before `TYPHOON_GC_LIB_DIR` | Unset or empty |
| `TYPHOON_GC_LIB_DIR` | Directory that holds `libgc.a` | Searched in the usual library directories of Homebrew and Linux, then in `lib` under `brew --prefix bdw-gc` |
| `TYPHOON_MEMORY_LIMIT` | Nothing: the value is checked, but this compiler has no memory limit. It is a positive whole number of MiB in plain digits, or `off` in any case; anything else is a usage error (`docs/DESIGN.md` §6.4) | Unset or empty |
| `NO_COLOR`, `CLICOLOR_FORCE`, `TERM` | Whether diagnostics are in colour ([Colour](#colour)) | Unset: in colour on a terminal |
| `TYPHOON_LSP_LOG` | `debug`: `typhoon lsp` logs every message, every check and every step of a request ([Editors](#editors)) | Unset: only what is out of the ordinary |
| `TYPHOON_GC_STRESS` | GC pressure mode of the programs, for testing: `<N>`, a positive whole number, collects before every `N`th allocation, and `<N>,poison` also overwrites unreachable blocks; anything else ends the program with a panic. The compiler is a Typhoon program too, and reads it (`docs/DESIGN.md` §5.1.1) | Unset or empty: off |

The native test suites ([Tests](#tests)) read these as well:

| Variable | Meaning | Default |
|---|---|---|
| `TYPHOON_COMPILER` | The compiler to test. A relative path with a separator that does not exist from the working directory is taken from the repository root | Unset or empty: no program is tested, only the suites themselves |
| `TYPHOON_GOLDEN_REQUIRE_COMPILER` | `1`: fail when there is no `TYPHOON_COMPILER` | Unset or empty: the same as `0` |
| `TYPHOON_RUNTIME_LIB` | The runtime to link the programs with | Unset or empty: built with Cargo |
| `TYPHOON_MILESTONE` | Milestone the golden suite enforces | The `CURRENT_MILESTONE` constant in `tests/support/milestones.rs` |
| `TYPHOON_GC_STRESS` | Passed on to the compiler and to every golden case that does not set the variable with `# env:` | Unset or empty: off |
| `TYPHOON_COMPILER_GC_STRESS` | Whether `TYPHOON_GC_STRESS` reaches the compiler: `0` keeps it away, and only the programs it builds get it; `1` gives it to both; anything else fails the run | Unset or empty: the same as `1` |
| `TYPHOON_REQUIRE_PID_NS` | `1`: fail, instead of leaving tests out, where Linux allows no PID namespace of their own | Unset or empty: leave them out |

## Tests

The native test suites are in [`crates/golden`](crates/golden/). They link with no
compiler, and test the one that `TYPHOON_COMPILER` names:

| Test | What it tests |
|---|---|
| `golden` | Every program of `tests/run/`, `tests/fail/` and `examples/`, as described below |
| `native_integration` | What such a program cannot express: the command line of the compiler, servers and their clients, signals, pipes, C code to link, programs of thousands of lines |
| `std_http_flood` | That a flood of requests to `std.http` takes linear time |

```sh
export TYPHOON_COMPILER=target/release/typhoon
cargo test --locked -p typhoon-golden                          # all three
cargo test --locked -p typhoon-golden --test golden -- run/    # some golden cases
```

`python3 .github/scripts/bootstrap.py --seed` builds the compiler from its
sources and runs all of this with it; `--skip-golden` leaves the tests out.
Without `TYPHOON_COMPILER`, `cargo test --locked --workspace` runs the unit tests
of the runtime, the checks of the standard library's manifest, and those that the
suites make of themselves and of the golden files. The compiler has unit tests of
its own, which `typhoon --self-test` runs.

Golden tests are plain Typhoon programs that declare their own expectations in
comments (`docs/DESIGN.md` §7.1). Each case has a name of its own.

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
TYPHOON_MILESTONE=M1 cargo test --locked -p typhoon-golden --test golden
TYPHOON_MILESTONE=M1 cargo test --locked -p typhoon-golden --test golden -- --ignored   # only the cases above M1
```

A `# wasm:` line says what a WebAssembly backend must do with a case. There is
none at present ([WebAssembly](#webassembly)), so only its form is checked.

## Self-hosting (bootstrap)

[`compiler/`](compiler/) is the compiler, written in Typhoon itself
(`docs/DESIGN.md` §6.5). A compiler written in Rust, since removed, built the
first release, `v0.1.0`. From then on it is built with the compiler of an
earlier release, the seed: the seed (stage0) builds the sources into stage1,
stage1 builds the same sources into stage2, and stage2 builds stage3. `v0.2.0`
is the first release built end-to-end by the self-hosted compiler — on Linux
x86-64 and arm64 and macOS arm64 — and `v0.2.2` is the current seed. To reproduce the
whole chain, with Python 3.9 or later besides what [Building](#building) asks
for:

```sh
cargo build --release --locked -p typhoon-runtime
python3 .github/scripts/bootstrap.py --seed
```

[`.github/bootstrap-seed.json`](.github/bootstrap-seed.json) names the release
and pins the SHA-256 of its archives, for Linux on x86-64 and arm64 and macOS
on Apple silicon. The script downloads the archive over HTTPS once, and checks
it in every run.

For a platform that no release has a seed for, `--stage0-ir` starts the chain
from the `stage2.ll` that a run on another machine left in its work directory,
from the same sources: it links stage0 from that IR with `clang` and then
requires all stages to emit the same IR again. This is how `v0.2.0`'s Linux
arm64 archive was first built, from the `stage2.ll` emitted on x86-64.

```sh
python3 .github/scripts/bootstrap.py --stage0-ir stage2.ll
```

The script fails unless stage1, stage2 and stage3 emit the same LLVM IR for
`compiler/main.ty`, byte for byte; stage2 and stage3 are the same executable
(on Linux); stage1, stage2 and stage3 pass their own `--self-test`, stage3 in an
empty directory, away from the sources; stage1 and stage2 pass the golden suite, and so do the programs of stage2 under the GC
pressure mode; and stage2 passes `native_integration` and `std_http_flood`.
Whether stage1 and stage2 are the same executable is only reported. CI runs it on
Linux for every pull request, and on Linux and macOS for every commit on `master`.

| Option | Effect |
|---|---|
| `--seed` | Starts from the release in `.github/bootstrap-seed.json` |
| `--seed-cache-dir DIR` | Where `--seed` keeps the archive; `$TYPHOON_SEED_CACHE_DIR`, or else `~/.cache/typhoon/seed`, by default. An archive in it with another SHA-256 is an error, and is not replaced |
| `--stage0 PATH` | Starts from this compiler instead; `target/release/typhoon` without any of these three options |
| `--stage0-ir PATH` | Starts from the LLVM IR of the compiler, linked with `$TYPHOON_CLANG`, or else `clang`, the runtime library and the static Boehm GC |
| `--compare-stage0-ir`, `--no-compare-stage0-ir` | Whether the IR that stage0 emits must be that of stage1 as well. By default it must with `--stage0` and `--stage0-ir`, and with `--seed` stage0 is not asked for it: `compiler/` goes on after a release, and a change to its code generator changes the IR |
| `--skip-golden` | Leaves out the native test suites, all three: only the stages, their IR and executables, and `--self-test` |
| `--observe-binary` | Reports whether stage2 and stage3 are the same executable without requiring it. Always in effect on systems other than Linux, such as macOS |
| `--work-dir DIR` | Where the stages, their IR and the logs go; `/tmp/typhoon-bootstrap` by default |

Two rules follow from starting with a release: `compiler/` may only use what the
seed supports, and the runtime must keep working with code that the seed
generated (`docs/DESIGN.md` §6.5).

## Repository layout

| Path | Contents |
|---|---|
| `compiler/` | The compiler, written in Typhoon; `compiler/main.ty` is its entry file |
| `crates/runtime` | The runtime, a Rust `staticlib` linked into every program: `ty_alloc`, `ty_print_*`, `ty_panic`, strings, lists, dicts, and what the standard library asks of the system |
| `crates/std-sources` | The standard library modules written in Typhoon (`crates/std-sources/std/`) and their manifest |
| `crates/golden` | The native test suites, which run any compiler executable |
| `tests/run/`, `tests/fail/` | Golden cases that must run, and cases that must be rejected |
| `examples/` | Runnable, tested example programs; `examples/prototype/` is the multi-module showcase |
| `bench/` | Benchmarks, each in Typhoon and in Go |
| `site/` | The website server, written in Typhoon |
| `web/` | The page of the website and its build script |
| `editors/vscode/` | The extension for VS Code |
| `docs/DESIGN.md` | The authoritative design document |
| `docs/rfcs/` | Accepted language and library RFCs |
| `.github/bootstrap-seed.json` | The release that the bootstrap starts from, with the SHA-256 of its archives |
| `tests/support/` | Rust helpers that the test suites share |
| `.github/scripts/bootstrap.py` | Builds and checks stage0 → stage3 |
| `.github/scripts/gen_stdsrc.py` | Generates the standard library table of `compiler/` from `crates/std-sources` |

## License

See [LICENSE](LICENSE).
