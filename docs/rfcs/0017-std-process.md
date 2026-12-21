# RFC-0017: Subprocess Execution (`std.process`) and Driver Filesystem Primitives

- **RFC Number**: 0017
- **Title**: Subprocess Execution (`std.process`) and Driver Filesystem Primitives
- **Status**: Accepted
- **Start Date**: 2026-12-21
- **Decision Date**: 2026-12-21
- **Depends on**: RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59)), RFC-0005 (Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60)), RFC-0006 (Accepted, [#69](https://github.com/Kilerd/typhoon/pull/69)), RFC-0007 (Accepted, [#70](https://github.com/Kilerd/typhoon/pull/70)), RFC-0009 (Accepted, [#74](https://github.com/Kilerd/typhoon/pull/74)), RFC-0010 (Accepted, [#75](https://github.com/Kilerd/typhoon/pull/75)), RFC-0012 (Accepted, [#82](https://github.com/Kilerd/typhoon/pull/82)), RFC-0013 (Accepted, [#84](https://github.com/Kilerd/typhoon/pull/84)), RFC-0015 (Accepted, [#119](https://github.com/Kilerd/typhoon/pull/119))
- **Related**: RFC-0008 (Enums and Pattern Matching, Accepted, [#72](https://github.com/Kilerd/typhoon/pull/72)), RFC-0016 (Compile-Time Reflection, Accepted, [#129](https://github.com/Kilerd/typhoon/pull/129))
- **Implementation Order**: Independent of `RFC-0008` (`enum` / `match`), `RFC-0016` (compile-time reflection), and `RFC-0015` block values; new `.ty` golden tests use `RFC-0015` semicolon terminators so they apply cleanly across the semicolon migration. Splits into two independent, parallelizable PRs: **PR A** (`std.process` subprocess API) and **PR B** (`std.fs` / `std.env` driver primitives + `IoError.not_found()`). Scheduled in milestone `B1` (`docs/DESIGN.md` §8) before self-hosting the native `driver` and `cli` in `B4`.
- **Tracking**: [#131](https://github.com/Kilerd/typhoon/pull/131)

## 1. Summary

This RFC adds synchronous subprocess execution to virtual module `std.process`, adds a portable `IoError.not_found()` predicate, and supplies the remaining filesystem and environment primitives required to self-host Typhoon's native `driver` and `cli`:

1. **Synchronous `Command` API in virtual module `std.process`**: Adds free function `process.command(program: str) -> Command` and three opaque types (`Command`, `Output`, `ExitStatus`) to the existing virtual module `std.process` (keeping `process.exit` unchanged and avoiding hybrid virtual/source modules prohibited by `RFC-0012` §4.2 #3). `Command` exposes chainable builder methods (`arg`, `args`, `stdin`, `env`, `env_clear`) and two synchronous execution methods: `output()` (captures `stdout`/`stderr`, feeds optional `stdin`) and `status()` (inherits `stdout`/`stderr`, manages `SIGINT` during wait). No `Child` handle or raw pipe descriptors are exposed in v1 (§4.1–§4.2).
2. **Direct `libc` POSIX implementation (`posix_spawnp`, internal `poll(2)`, `waitpid`)**: Implemented directly on `libc` (no Rust `std::process::Command`, no `fork` + `exec`) to avoid pulling `std::process` into every native staticlib binary and to stay safe alongside Boehm GC threads. Restores `SIGPIPE` to `SIG_DFL` in children (`RFC-0010` §4.4 #4), clears child signal masks (`RFC-0010` §4.5 #8), flushes stdout before spawning, keeps child pipe ends blocking with `FD_CLOEXEC`, multiplexes `stdin`/`stdout`/`stderr` through runtime-internal `poll(2)` to prevent pipe deadlocks, ignores `EPIPE` on `stdin` writes, and guarantees `kill(SIGKILL)` + `waitpid` reaping on every error path (§4.3–§4.6).
3. **Reuse of `std.io.IoError` plus inline `IoError.not_found()`**: Reuses `IoErrKind` (`1..=6`) with zero new error kinds and adds portable `IoError.not_found(self) -> bool` (`Targets::Both`), lowered inline as `TyIoError.kind == 1` on both LLVM and WebAssembly (mirroring `RFC-0013`'s `would_block()`) with zero new runtime exports (§4.7).
4. **Driver filesystem and environment primitives (independent PR B)**: Adds six primitives—`fs.create_dir_all`, `fs.remove_file`, `fs.remove_dir_all`, `fs.make_temp_dir`, `fs.canonicalize`, and `env.current_exe`—the exact set `driver` and `cli` lack today (including `RFC-0007` §4.4 #2 `@link` symlink deduplication). Enforces strict security invariants: `remove_dir_all` strips trailing `'/'` before any syscall, operates through a parent directory descriptor (`fstatat(AT_SYMLINK_NOFOLLOW)` + `openat(O_NOFOLLOW | O_DIRECTORY)` + `unlinkat`) so neither the final component nor any descendant follows symlinks, and rejects root/`.`/`..` paths before touching disk; `make_temp_dir` rejects `/` / `..` / NUL in `prefix` and atomically creates a `0700` directory via `mkdtemp` (§4.8).
5. **Native-only boundary and zero wasm overhead**: `process.exit` and `IoError.not_found()` remain `Targets::Both`; every new function and opaque type in `std.process`, `std.fs`, and `std.env` is `Targets::NativeOnly` (compile-time error on wasm/playground, including type annotations and opaque method calls in mixed-target modules). `typhoon_rt.wasm` adds **+0 B** with unchanged exports and function bodies, `loader.js` has zero changes, and unaffected programs emit byte-identical LLVM IR and user wasm (§4.9–§4.10).

Design options are compared in §6, resolved questions and implementation verification items are in §7, and the decision record is in §8.

## 2. Motivation

Milestone `B1` (`docs/DESIGN.md` §8) prepares the three language and library prerequisites for self-hosting Typhoon's native compiler (`B2`–`B5`): `enum` + `match` (`RFC-0008`), compile-time reflection (`RFC-0016`), and `std.process` (`RFC-0017`). During `B4`, Typhoon replaces the Rust `driver` and `cli` crates for native compilation (keeping `crates/runtime` in Rust, and keeping the WebAssembly backend and browser playground outside self-hosting).

An audit of `crates/driver` and `crates/cli` shows that production compiler code spawns external processes at **exactly three sites**:

| Call site | Source location | Program lookup | `stdin` | `stdout` / `stderr` | Env & `cwd` | Result handling |
|---|---|---|---|---|---|---|
| `clang` optimize + link | `crates/driver/src/lib.rs:460-528` | `TYPHOON_CLANG`, else bare `"clang"` via `PATH` | Feeds full LLVM IR by default; none under `--keep-temps` (passes `.ll` path) | Both captured; concatenated into link diagnostic on failure | Inherited | Checks `success()`; distinguishes missing executable (`not_found()`) to show toolchain install help (`lib.rs:581-587`) |
| `brew --prefix bdw-gc` | `crates/driver/src/toolchain.rs:121-137` | Bare `"brew"` via `PATH` | None | Captures `stdout` (UTF-8, trimmed + `"/lib"`) | Inherited | Fallback probe only; spawn failure or non-zero exit treated as not found |
| `typhoon run` child execution | `crates/cli/src/run.rs:18-54` | Absolute scratch binary path | Inherited | Inherited | Inherited | Propagates normal exit code or `128 + sig` on signal death; parent guards `SIGINT` and clears child signal mask (`RFC-0010` §4.5 #8) |

Several operations sometimes assumed to require subprocesses do **not** exist in the compiler:
- Binary dependency verification (`crates/driver/src/deps.rs:1-5, 156-160`) reads Mach-O load commands and ELF `DT_NEEDED` entries directly from bytes via `fs.read_bytes`; it never invokes `otool` or `ldd`.
- `@link` C sources, object files, and static archives are passed directly into the single `clang` invocation (`crates/driver/src/lib.rs:499-501`).
- `typhoon run` does not forward `SIGTERM` (`RFC-0010` §4.5 #8).
- Setting `cwd`, clearing environments, and injecting per-child variables appear only in the Rust test harness (`crates/driver/src/lib.rs:680-729`), which stays in Rust under an external-compiler mode (`docs/DESIGN.md` §8, `B4`). However, `env` and `env_clear` are already promised by `RFC-0010` §4.18 #5 and are trivial to include in `posix_spawnp`'s `envp` construction.

**Why `stdin` IR piping must be retained**: An earlier alternative considered writing LLVM IR to a temporary `.ll` file and passing its path to `clang` to avoid feeding `stdin`. However, `crates/codegen/src` emits LLVM IR without a `source_filename` header (and without a target triple, `crates/driver/src/lib.rs:530-531`). When `clang` reads a `.ll` file on disk, LLVM uses the input path as the module identifier and can emit an `STT_FILE` symbol containing that temporary directory path. Because scratch directories have unique per-run names, that path risks breaking `B5`'s requirement that Linux `stage2` and `stage3` compiler binaries are byte-identical (`docs/DESIGN.md` §8). Piping IR over `stdin` (`-x ir - -x none`) eliminates transient paths from the input and adds only one writable descriptor to the runtime's internal `poll(2)` loop (to be verified empirically in §7).

**Missing driver filesystem and environment primitives**: `std.fs` currently provides only reading, writing, listing, and file-kind predicates (`RFC-0006`, `RFC-0010`), and `std.env` provides only `args()` and `get()`. `RFC-0010` §4.19 explicitly deferred directory creation and file/directory deletion to the subprocess RFC. Auditing `crates/driver` identifies six required primitives:

| Needed primitive | Rust driver location | Why needed |
|---|---|---|
| `fs.create_dir_all` | `lib.rs:477, 488`, `temp.rs:29` | Create output parent directories and scratch directories |
| `fs.remove_file` | `deps.rs:188, 195` | Remove built binary when dynamic-dependency check fails |
| `fs.remove_dir_all` | `temp.rs:28, 47` | Clean up scratch directories on exit |
| `fs.make_temp_dir` | `temp.rs:20-31` | Create a unique scratch directory for `typhoon run` (replaces `temp_dir() + pid + counter` with atomic `mkdtemp`) |
| `fs.canonicalize` | `link.rs:100-107` | Deduplicate `@link` inputs across symlinks (`RFC-0007` §4.4 #2, `crates/driver/tests/ffi.rs:388`) |
| `env.current_exe` | `toolchain.rs:49` | Locate `libtyphoon_runtime.a` next to the running compiler binary |

For passing `@link` file paths to `clang` without dereferencing symlinks (preserving `#include "x.h"` resolution relative to the symlink's directory and preventing leading `-` from being parsed as a flag, `crates/driver/src/link.rs:106-123`), the self-hosted driver can pass the un-dereferenced relative path with a `"./"` prefix whenever it does not start with `'/'`, avoiding any need for `env.current_dir()` in v1 while using `fs.canonicalize` strictly as the deduplication key.

| Goal | Design consequence |
|---|---|
| Python-like readability | Concise `process.command("clang").args([...]).stdin(ir).output()?`, `st.success()`, `st.exit_code()`, `err.not_found()`. |
| Rust-like strong typing | Opaque `Command`, `Output`, `ExitStatus` handles; fallible OS operations return `Result<T, io.IoError>`; pre-spawn validation rejects malformed NUL/env inputs cleanly. |
| `struct`, not `class` | Fits cleanly in the virtual `std` table as opaque types with methods (matching `std.net`), with no inheritance and no GC finalizers. |
| Compiled, single binary, fast builds | Thin `libc` wrappers (`posix_spawnp`, `poll`, `waitpid`, `mkdir`, `unlink`, `openat`, `unlinkat`, `mkdtemp`, `realpath`); zero new crates, zero new dynamic libraries. |
| Performance close to Go | Zero-copy `str` retention for `stdin(ir)`; `poll(2)` avoids spawning helper OS threads for pipe draining; inline `IoError.not_found()` compiles to two instructions. |
| Native/wasm parity | `Targets::NativeOnly` compile-time rejection on wasm/playground for new items; `process.exit` and `IoError.not_found()` stay `Targets::Both`; `typhoon_rt.wasm` +0 B. |

## 3. Guide-level explanation

All examples use `RFC-0001`–`RFC-0015` syntax (`;` statement terminators, `#` comments, `is Ok` / `is Err` / `is None` narrowing, `str.strip()`, `bytes.decode()`, `bytes.decode_lossy()`), so they compile without waiting for `RFC-0008` `match` or `RFC-0015` block values.

### 3.1 Invoking `clang` with IR over `stdin` and detecting missing toolchains

```typhoon
import std.env;
import std.process;

fn link_ir(ir: str, runtime_lib: str, gc_lib: str, out_path: str) -> Result<None, str> {
    let clang_opt = env.get("TYPHOON_CLANG");
    let mut clang = "clang";
    if clang_opt is not None {
        clang = clang_opt;
    }

    let cmd = process.command(clang);
    cmd.args(["-O2", "-Wno-override-module", "-x", "ir", "-", "-x", "none"]);
    cmd.args([runtime_lib, gc_lib, "-o", out_path]);
    cmd.stdin(ir);

    let out = cmd.output();
    if out is Err {
        if out.not_found() {
            return Err(f"cannot run `{clang}`: executable not found (set TYPHOON_CLANG)");
        }
        return Err(f"failed to run `{clang}`: {out.message()}");
    }

    if not out.status().success() {
        let diag = out.stderr().decode_lossy() + out.stdout().decode_lossy();
        return Err(f"link failed (exit {out.status().exit_code()}):\n{diag}");
    }
    return Ok(None);
}
```

`cmd.args(...)` and `cmd.stdin(ir)` mutate `cmd` in place and return `cmd`, so callers may either write multi-line statements (discarding the returned `Command` under `RFC-0015` §4.9 #1) or chain calls in a single expression (§3.2, §3.3). When `cmd.output()` returns `Err`, `out.not_found()` distinguishes a missing binary (`ENOENT` / `ENOTDIR`) from permission or other OS errors.

### 3.2 Probing `brew --prefix bdw-gc` and locating the runtime via `env.current_exe()`

```typhoon
import std.env;
import std.fs;
import std.process;

fn probe_brew_gc_lib() -> str | None {
    let out = process.command("brew").args(["--prefix", "bdw-gc"]).output();
    if out is Err {
        return None;
    }
    if not out.status().success() {
        return None;
    }
    let prefix = out.stdout().decode();
    if prefix is Err {
        return None;
    }
    let candidate = prefix.strip() + "/lib/libgc.a";
    if fs.is_file(candidate) {
        return candidate;
    }
    return None;
}

fn find_self_exe() -> str | None {
    let exe = env.current_exe();
    if exe is Err {
        return None;
    }
    return exe;
}
```

### 3.3 Scratch build and execution (`typhoon run`)

```typhoon
import std.fs;
import std.process;

fn compile_and_run(
    ir: str,
    runtime_lib: str,
    gc_lib: str,
    program_args: list<str>,
) -> Result<None, str> {
    let scratch_res = fs.make_temp_dir("typhoon-run-");
    if scratch_res is Err {
        return Err(scratch_res.message());
    }
    let scratch = scratch_res;
    let bin_dir = scratch + "/bin";
    let mk_res = fs.create_dir_all(bin_dir);
    if mk_res is Err {
        let _ = fs.remove_dir_all(scratch);
        return Err(mk_res.message());
    }

    let bin_path = bin_dir + "/app";
    let link_out = process.command("clang")
        .args(["-O2", "-Wno-override-module", "-x", "ir", "-", "-x", "none"])
        .args([runtime_lib, gc_lib, "-o", bin_path])
        .stdin(ir)
        .output();
    if link_out is Err {
        let _ = fs.remove_dir_all(scratch);
        if link_out.not_found() {
            return Err("cannot run `clang`: executable not found");
        }
        return Err(link_out.message());
    }
    if not link_out.status().success() {
        let _ = fs.remove_dir_all(scratch);
        return Err(link_out.stderr().decode_lossy() + link_out.stdout().decode_lossy());
    }

    let status = process.command(bin_path).args(program_args).status();
    let _ = fs.remove_dir_all(scratch);
    if status is Err {
        return Err(status.message());
    }
    process.exit(status.exit_code());
}
```

`clang -o bin_path` writes a real executable with execute permissions (`fs.write_bytes` creates `0o666` files without execute bits, so it is never used for binaries). `status()` inherits the parent's `stdin`, `stdout`, and `stderr`, guards `SIGINT` while waiting so Ctrl-C terminates the child rather than the wrapper, and returns an `ExitStatus` whose `exit_code()` maps normal exits to `0..=255` and signal deaths to `128 + sig`—ready to pass directly to `process.exit(...)`. Because Typhoon has no `Drop` destructors, the caller explicitly cleans up `scratch` on every early error path as well as before `process.exit`.

### 3.4 Isolated child environments, signal inspection, and `Command` reuse

```typhoon
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    let cmd = process.command("/bin/sh");
    cmd.args(["-c", "printf '%s' \"$GREETING\""]);
    cmd.env_clear();
    cmd.env("GREETING", "hello");

    let first = cmd.output()?;
    print(first.status().success(), first.stdout().decode_lossy());

    cmd.env("GREETING", "again");
    let second = cmd.output()?;
    print(second.status().code(), second.stdout().decode_lossy());

    let killed = process.command("/bin/sh").args(["-c", "kill -TERM $$"]).output()?;
    print(killed.status().code(), killed.status().signal(), killed.status().exit_code());
    return Ok(None);
}
```

Expected output (on Unix where `SIGTERM == 15`):

```text
True hello
0 again
None 15 143
```

## 4. Reference-level design

### 4.1 Module layout, items, and signatures

1. **Virtual module placement (`std.process`)**: All new subprocess items live in the existing virtual module `std.process` (`crates/sema/src/stdlib.rs:239, 390-395`), matching `RFC-0010` §4.1 #3 ("`std.process` holds only `exit` in this RFC, and a later RFC adds subprocesses to it"). A source-written `crates/std-sources/std/process.ty` is disallowed by `RFC-0012` §4.2 #3 ("No hybrid modules"), and `std.process.exit` cannot move out of the virtual table because its divergence depends on `StdFn::ProcessExit` (`crates/sema/src/stdlib.rs:523-532, 583-590`, `RFC-0010` §4.3 #1). Virtual modules export only free functions and opaque types (`StdItemKind`, `stdlib.rs:213-218`), so `Command`, `Output`, and `ExitStatus` follow the exact opaque-type pattern established by `std.net` (`RFC-0013` §4.1–§4.2).
2. **Complete item table**:

| Module | Item | Kind / Signature | Targets | PR |
|---|---|---|---|---|
| `std.process` | `exit` | `fn exit(code: int)` *(existing diverging statement, unchanged)* | `Both` | — |
| `std.process` | `command` | `fn command(program: str) -> Command` | `NativeOnly` | A |
| `std.process` | `Command` | opaque type | `NativeOnly` | A |
| `std.process` | `Output` | opaque type | `NativeOnly` | A |
| `std.process` | `ExitStatus` | opaque type | `NativeOnly` | A |
| `std.fs` | `create_dir_all` | `fn create_dir_all(path: str) -> Result<None, io.IoError>` | `NativeOnly` | B |
| `std.fs` | `remove_file` | `fn remove_file(path: str) -> Result<None, io.IoError>` | `NativeOnly` | B |
| `std.fs` | `remove_dir_all` | `fn remove_dir_all(path: str) -> Result<None, io.IoError>` | `NativeOnly` | B |
| `std.fs` | `make_temp_dir` | `fn make_temp_dir(prefix: str) -> Result<str, io.IoError>` | `NativeOnly` | B |
| `std.fs` | `canonicalize` | `fn canonicalize(path: str) -> Result<str, io.IoError>` | `NativeOnly` | B |
| `std.env` | `current_exe` | `fn current_exe() -> Result<str, io.IoError>` | `NativeOnly` | B |

3. **Complete method table**:

| Receiver type | Method | Signature | Targets | PR |
|---|---|---|---|---|
| `std.process.Command` | `arg` | `fn arg(self, value: bytes \| str) -> Command` | `NativeOnly` | A |
| `std.process.Command` | `args` | `fn args(self, items: list<str>) -> Command` | `NativeOnly` | A |
| `std.process.Command` | `stdin` | `fn stdin(self, data: bytes \| str) -> Command` | `NativeOnly` | A |
| `std.process.Command` | `env` | `fn env(self, name: str, value: str) -> Command` | `NativeOnly` | A |
| `std.process.Command` | `env_clear` | `fn env_clear(self) -> Command` | `NativeOnly` | A |
| `std.process.Command` | `output` | `fn output(self) -> Result<Output, io.IoError>` | `NativeOnly` | A |
| `std.process.Command` | `status` | `fn status(self) -> Result<ExitStatus, io.IoError>` | `NativeOnly` | A |
| `std.process.Output` | `status` | `fn status(self) -> ExitStatus` | `NativeOnly` | A |
| `std.process.Output` | `stdout` | `fn stdout(self) -> bytes` | `NativeOnly` | A |
| `std.process.Output` | `stderr` | `fn stderr(self) -> bytes` | `NativeOnly` | A |
| `std.process.ExitStatus` | `code` | `fn code(self) -> int \| None` | `NativeOnly` | A |
| `std.process.ExitStatus` | `signal` | `fn signal(self) -> int \| None` | `NativeOnly` | A |
| `std.process.ExitStatus` | `success` | `fn success(self) -> bool` | `NativeOnly` | A |
| `std.process.ExitStatus` | `exit_code` | `fn exit_code(self) -> int` | `NativeOnly` | A |
| `std.io.IoError` | `not_found` | `fn not_found(self) -> bool` | `Both` | B |

4. **Opaque type rules (`crates/sema/src/types.rs`)**: `OpaqueKind` adds `Command`, `Output`, and `ExitStatus` (mangled symbol names `std$process$Command`, `std$process$Output`, `std$process$ExitStatus`; qualified diagnostic names `std.process.Command`, `std.process.Output`, `std.process.ExitStatus`). Matching `std.net`'s opaque handles (`RFC-0013` §4.2 #1):
   - No constructors (`process.Command(...)` reports ``the type `std.process.Command` has no constructor``).
   - `has_repr() == false` (cannot be passed directly to `print`/`eprint`; print `st.exit_code()` or `st.code()` instead).
   - No `==`, `!=`, `<`, `<=`, `>`, `>=` (`opaque_compare_error`, without `IoError`'s `.message()` help); `is` / `is not` compares reference identity.
   - No user `impl` blocks or trait implementations; uses the null-pointer niche in `T | None`.
   - No GC finalizers: `Command`, `Output`, and `ExitStatus` hold only GC-managed data and integers—never live OS file descriptors or child PIDs—so no `close()` method is needed.
5. **No keyword arguments**: Built-in standard functions and opaque methods accept positional arguments only (`crates/sema/src/stdlib.rs`, `RFC-0006` §4.7 #6).
6. **Must-use**: `output()`, `status()`, `create_dir_all()`, `remove_file()`, `remove_dir_all()`, `make_temp_dir()`, `canonicalize()`, and `current_exe()` return `Result<..., io.IoError>`, so discarding them as an expression statement reports ``unused `Result` value`` (`RFC-0004` §4.5 #2). `Command` builder methods return `Command` (not `Result`), so statement calls such as `cmd.arg("-O2");` are valid under `RFC-0015` §4.9 #1 (`crates/sema/src/must_use.rs:52, 180-186`).

### 4.2 `Command`, `Output`, and `ExitStatus` semantics

1. **In-place mutation + `Self` return convention**: Unlike collection mutators (`bytes.append`, `bytes.extend`, `bytes.clear`, `list.append`), streaming writers (`JsonWriter.*` in `crates/std-sources/std/json.ty`), and lifecycle mutators (`Poller.unregister`, `*.close` in `crates/sema/src/stdlib/net.rs`)—all of which return `None`—`Command`'s five configuration methods (`arg`, `args`, `stdin`, `env`, `env_clear`) mutate `self` in place and **return `self` (`Command`)**. Because `RFC-0015` §4.9 #1 permits any non-`Result` call statement ending in `;` to discard its result, returning `Command` supports both fluent one-liners (`process.command("brew").args(["--prefix", "bdw-gc"]).output()?`) and multi-line conditional configuration (`cmd.args(...); cmd.stdin(ir);`) at zero allocation cost (the runtime returns the same `TyCommand*` pointer). Note that because configuration methods mutate `self` in place, `let b = a.arg("x");` aliases and mutates `a` (§5 #7, §6.6). Returning `None` is compared in §6.6.
2. **Value snapshots (no aliasing with mutable buffers/lists)**:
   - `process.command(program: str)` stores `program` (immutable `str`) with empty argument list, `stdin = None`, `inherit_env = true`, and empty env overrides. `process.command` never fails or panics; invalid `program` values are diagnosed at `output()` / `status()` (§4.3 #1).
   - `arg(self, value: bytes | str) -> Command` reuses `Checker::check_bytes_or_str_arg` (`crates/sema/src/builtin_args.rs:120`, called from `crates/sema/src/stdlib.rs:534, 704`, matching `io.write` and `TcpStream.write`). It appends one raw byte-string argument to `self`. If `value` is a `bytes`, its current bytes are copied immediately so later mutations to `value` do not alter `cmd`; if `value` is a `str`, its immutable UTF-8 bytes may be retained or copied identically.
   - `args(self, items: list<str>) -> Command` iterates `items` at call time and appends each element in order; later mutations to `items` do not affect `cmd`. (Because Typhoon has no `list<bytes | str>` type, `args` accepts `list<str>`, matching `env.args() -> list<str>` and string-literal lists; callers passing raw byte arguments call `cmd.arg(b)` in a loop.)
   - **Non-UTF-8 argument boundary**: Allowing `bytes | str` in `Command.arg` ensures `std.process` itself can pass arbitrary non-NUL raw bytes to a child process on Unix. However, `std.env.args()` decodes parent command-line arguments lossily with U+FFFD (`RFC-0006` §4.2 #3, `crates/runtime/src/io.rs:309-319`). Consequently, a self-hosted `typhoon run -- ARGS` using `env.args()` will replace invalid UTF-8 bytes with U+FFFD rather than forwarding raw bytes (unlike Rust's `crates/cli/tests/cli.rs:528` test). Adding `env.args_bytes() -> list<bytes>` later is purely additive and plugs directly into `Command.arg(bytes | str)` (§7 prerequisite confirmation).
   - `stdin(self, data: bytes | str) -> Command` reuses `Checker::check_bytes_or_str_arg`. It sets (or replaces) `self`'s configured `stdin` payload with a snapshot of `data`'s bytes at call time: for `bytes`, the bytes are copied immediately so later mutations to the buffer cannot affect `cmd`; for `str`, the immutable `str` reference may be retained directly (zero copy for multi-megabyte LLVM IR). Passing an empty value (`""` or `b""`) sets `stdin` to a configured empty payload (distinct from unset in `status()`, see #5).
   - `env(self, name: str, value: str) -> Command` records an override `name = value` for the child. If called repeatedly with the same `name`, the last value wins (exact byte comparison on `name`). `value` is `str`, matching `std.env.get(name: str) -> str | None` (`RFC-0010` §4.6).
   - `env_clear(self) -> Command` sets `inherit_env = false` and removes any `env(...)` overrides previously added to `self`, matching Rust `Command::env_clear()`. Subsequent `cmd.env(k, v)` calls populate the cleared environment.
3. **`Command` reuse**: Neither `output()` nor `status()` consumes or mutates `self`. Calling `output()` or `status()` multiple times on the same `Command` spawns a fresh child each time using the current configuration; calling builder methods between runs updates subsequent runs (§3.4).
4. **`output()` stdio contract**:
   - `stdin`: if `cmd.stdin(...)` was **not** called (or was set to a 0-byte payload), the child's fd 0 is connected to `/dev/null` (`O_RDONLY`), so the child reads immediate EOF and never blocks on the parent's terminal. If a non-empty `stdin` payload was set, the child's fd 0 is connected to a pipe fed by the runtime's `poll` loop (§4.6).
   - `stdout` and `stderr`: connected to fresh pipes captured to EOF by the runtime's `poll` loop (§4.6).
5. **`status()` stdio contract**:
   - `stdout` and `stderr`: always inherited directly from the parent process (fds 1 and 2).
   - `stdin`: if `cmd.stdin(...)` was **not** called, the child inherits the parent's fd 0 directly (zero pipes created, matching `typhoon run`). If `cmd.stdin(...)` **was** called, the child's fd 0 receives the configured payload (connected to `/dev/null` if empty, or fed over a single pipe via the same non-blocking `poll` loop with `EPIPE` ignored, while fds 1 and 2 remain inherited). This ensures `cmd.stdin(data).status()?` works as expected instead of silently discarding `data` and hanging on terminal stdin.
6. **`Output` methods**:
   - `out.status() -> ExitStatus` returns the child's `ExitStatus`.
   - `out.stdout() -> bytes` and `out.stderr() -> bytes` each return a **fresh `bytes` copy** of the captured output (matching `JsonWriter.to_bytes()` in `crates/std-sources/std/json.ty:241` and `env.args()` in `crates/runtime/src/io.rs:239`), so mutating the returned `bytes` does not corrupt subsequent reads of `out`.
7. **`ExitStatus` methods**:
   - `st.code() -> int | None`: `WEXITSTATUS(raw)` (`0..=255`) when `WIFEXITED(raw)` is true; `None` otherwise.
   - `st.signal() -> int | None`: `WTERMSIG(raw)` (`>= 1`) when `WIFSIGNALED(raw)` is true; `None` otherwise.
   - `st.success() -> bool`: `True` iff `WIFEXITED(raw) && WEXITSTATUS(raw) == 0`.
   - `st.exit_code() -> int`: shell-style exit status guaranteed to lie in `0..=255` (matching `crates/cli/src/run.rs:58-71`, which clamps to `u8` with fallback `1`; note that the test-harness helper `crates/driver/src/lib.rs:748-760` returns `i32` with fallback `-1`):
     - If `WIFEXITED(raw)`: `WEXITSTATUS(raw)`.
     - If `WIFSIGNALED(raw)`: `128 + sig` when `1 <= sig <= 127`; otherwise `1` (defensive clamp so passing `st.exit_code()` directly to `process.exit(...)` can never trigger `RFC-0010` §4.3 #3's range panic).
     - Fallback (unreachable for normal `waitpid(..., 0)` termination): `1`.

### 4.3 Pre-spawn validation, `PATH` resolution, and `posix_spawnp`

1. **Strict pre-spawn validation**: Before opening `/dev/null`, creating pipes, modifying `SIGINT`, or calling `posix_spawnp`, both `output()` and `status()` validate the `Command` configuration:
   - `program` is empty (`""`) or contains a NUL byte (`0x00`): return `Err(io_error_with_verb("run", IoErrKind::NotFound, program_bytes))` (consistent with `RFC-0006` §4.5 #4 and `crates/runtime/src/fs.rs:29, 172` where empty/NUL paths map to `NotFound`, so `e.not_found()` is `True`).
   - Any element of `args` contains a NUL byte (`0x00`): return `Err(io_error_with_verb("run", IoErrKind::Other, program_bytes))`.
   - Any entry in `env` has a `name` that fails `crate::env::is_valid_env_name` (`crates/runtime/src/env.rs:29-33`: empty, contains `'='`, or contains `0x00`), or a `value` containing `0x00`: return `Err(io_error_with_verb("run", IoErrKind::Other, program_bytes))`.
2. **Constructing `argv` and `envp`**:
   - `argv[0]` is `program` (NUL-terminated), followed by each configured argument (NUL-terminated), followed by `NULL`.
   - `envp`:
     - Because `libc 0.2.189` does not export `environ` on Unix, the runtime accesses the current process environment via `unsafe extern "C" { static environ: *const *const c_char; }` on Linux and `unsafe extern "C" { fn _NSGetEnviron() -> *mut *const *const c_char; }` on macOS.
     - If `inherit_env == true` and `env` overrides are empty: pass the process's existing `environ` pointer directly (zero allocations and zero copying; Typhoon programs are single-threaded and never call `setenv`/`putenv`, `RFC-0010` §4.18 #5).
     - Otherwise: build a fresh `Vec<CString>` starting from either empty (`inherit_env == false`) or a copy of current `environ` entries (`inherit_env == true`), applying overrides in insertion order (replacing any existing entry whose key prefix before the first `'='` matches byte-for-byte, or appending `NAME=VALUE\0`), followed by `NULL`.
3. **`PATH` resolution contract**:
   - **Rule**: If `program` contains `'/'`, the runtime executes `program` directly with no `PATH` lookup. If `program` does **not** contain `'/'`, the runtime searches the **parent process's `PATH`**—ignoring any `PATH` override set by `cmd.env("PATH", ...)` and ignoring `cmd.env_clear()`. The child still receives its own configured `envp` (including any overridden or cleared `PATH`). Callers that want to run a binary outside the parent's `PATH` pass a path containing `'/'` (such as `./tool` or `/opt/bin/clang`).
   - **Platform nuances and cross-OS safeguard**: POSIX.1-2008 specifies that `posix_spawnp` searches the caller's `PATH` (`getenv("PATH")`), not `envp`'s `PATH` (falling back to the OS default path—`/bin:/usr/bin` on Linux glibc, `/usr/local/bin:/bin:/usr/bin` on musl, and `/usr/bin:/bin` on macOS Darwin—when parent `PATH` is unset, and treating empty `PATH` segments as `.`). Both modern Linux glibc (`sysdeps/unix/sysv/linux/spawni.c`) and macOS Darwin `posix_spawnp` follow this rule. However, because `posix_spawnp` implementations across Unix libc versions have historically differed on `envp` `PATH` overrides, empty `PATH` handling, macOS `ENOEXEC` fallback to `/bin/sh`, and non-searchable `PATH` directories (`EACCES` on glibc vs. `ENOENT` on macOS, §4.11 #3):
     - When `program` contains `'/'`, call `libc::posix_spawn` directly.
     - When `program` does not contain `'/'`, call `libc::posix_spawnp`. PR A includes a cross-OS integration test on Linux and macOS CI explicitly verifying that `cmd.env("PATH", ...)` and `cmd.env_clear()` do **not** redirect lookup away from parent `PATH`, and verifying `EACCES` vs `ENOENT` behavior (§4.11, §7). If any supported target libc is observed consulting `envp`'s `PATH`, the runtime resolves bare names against parent `getenv("PATH")` and calls `libc::posix_spawn` directly so the normative rule holds identically on every OS.
4. **Direct `libc::posix_spawnp` (no `fork` + `exec`, no `std::process::Command`)**:
   - **GC thread safety**: Boehm GC may spawn internal parallel marker threads (`RFC-0010` §4.5 #1), making `fork` + `exec` fragile (only async-signal-safe calls are legal in the child) and expensive (page-table duplication on large self-hosting compiler heaps). `posix_spawn` / `posix_spawnp` avoids both issues (`libc 0.2.189` in `crates/runtime/Cargo.toml:14` provides all required bindings on Linux and macOS).
   - **Binary size**: `crates/runtime` is linked as a staticlib without `--gc-sections` (`RFC-0010` §4.17 #6). Calling `libc` directly avoids linking Rust's `std::process` machinery into every native binary (following `crates/runtime/src/fs.rs:237-238, 324-325`).
   - **Return-value convention**: Unlike most POSIX syscalls, `posix_spawn` and `posix_spawnp` return `0` on success and a **positive error number directly as their return value** on failure (they do **not** return `-1` and set `errno`). The runtime MUST map the return value `rc` directly via `IoErrKind::from_errno(rc)` when `rc != 0`, never reading `crate::errno::get()`!
   - **glibc ≥ 2.24 exec-failure reporting**: On macOS, `__posix_spawn` is a kernel syscall and always reports `ENOENT`/`ENOTDIR`/`EACCES` synchronously via `rc`. On Linux, glibc ≥ 2.24 and musl ≥ 1.1.24 likewise report exec failure synchronously via `rc` (older glibc < 2.24 returned `0` and exited the child with status `127`). CI and build-cluster glibc versions are verified during PR A (§7).

### 4.4 Signal hygiene (`SIGPIPE`, signal mask, and `SIGINT` in `status()`)

1. **Child signal attributes (`posix_spawnattr_t`)**: Every child spawned by either `output()` or `status()` configures `posix_spawnattr_t` with:
   - `POSIX_SPAWN_SETSIGDEF` with a `sigset_t` containing `SIGPIPE` (`posix_spawnattr_setsigdefault`), restoring `SIGPIPE` to `SIG_DFL` in the child. This fulfills `RFC-0010` §4.4 #4, counteracting `ty_rt_init`'s global `SIGPIPE = SIG_IGN` (`crates/runtime/src/process.rs:117-127`), which would otherwise persist across `exec` and break Unix pipelines run as subprocesses.
   - `POSIX_SPAWN_SETSIGMASK` with an empty `sigset_t` (`posix_spawnattr_setsigmask`), guaranteeing every child starts with no blocked signals regardless of the parent's inherited signal mask (`RFC-0010` §4.5 #8).
   - `posix_spawnattr_destroy` and `posix_spawn_file_actions_destroy` are always called on every exit path.
2. **`status()` parent `SIGINT` guard**: Mirrors `RFC-0010` §4.5 #8 and `crates/cli/src/run.rs:79-120`:
   - Before spawning in `status()`, query the parent's current `SIGINT` action with `sigaction(SIGINT, null, &mut prev)`:
     - If `prev.sa_sigaction == SIG_DFL`: install a no-op handler `extern "C" fn noop_sigint(_: c_int) {}` with `sa_flags = 0` and empty `sa_mask`. Because a caught signal is reset to `SIG_DFL` across `exec`, the child starts with default `SIGINT` handling while the parent survives Ctrl-C, retries `waitpid` (and any `stdin` `poll`) on `EINTR`, and observes the child's death by `SIGINT` (`exit_code() == 130`).
     - If `prev.sa_sigaction == SIG_IGN`: install nothing. Both parent and child keep `SIG_IGN`, preserving background job semantics (`typhoon run app.ty &`).
     - If `prev.sa_sigaction` is any installed handler (in particular, `std.signal.catch_shutdown()`'s `shutdown_handler` in `crates/runtime/src/signal.rs:47`): install nothing. The parent's handler remains active (first Ctrl-C records shutdown requested; second ends the parent per `RFC-0010` §4.5 #3), while `exec` automatically resets the child's `SIGINT` (and `SIGTERM`) to `SIG_DFL`.
   - When `status()` installed `noop_sigint`, an RAII drop guard unconditionally restores `prev` via `sigaction(SIGINT, &prev, null)` before `status()` returns—whether spawning failed, `stdin` piping failed, or `waitpid` succeeded or failed.
3. **`output()` does not alter `SIGINT`**: A program calling `output()` (such as a compiler invoking `clang`) wants Ctrl-C to interrupt the parent normally (`RFC-0010` §4.5 #8: "Compilation itself can still be interrupted as before"). `output()` therefore leaves the parent's `SIGINT` disposition untouched.
4. **Known limitation — inherited `SIGCHLD = SIG_IGN`**: If the parent process was started with `SIGCHLD` set to `SIG_IGN` (causing the kernel to auto-reap terminated children), `waitpid` fails with `ECHILD`, which `output()` / `status()` report as `Err(IoError)` (`Other`). This matches Rust's `std::process::Command` and is documented as a known Unix limitation (§5 #8).

### 4.5 File descriptor hygiene and pre-spawn stdout flush

1. **Pre-spawn stdout flush**: Both `output()` and `status()` call `ty_rt_flush_stdout()` before spawning the child (extending the flush points of `RFC-0010` §4.2 #6). Pending parent `print` / `io.write` output therefore always precedes child output when `status()` inherits stdout or when parent stdout is redirected to a file that the child inspects.
2. **Standard descriptors `0..=2` guaranteed open**: `init_process()` (`crates/runtime/src/process.rs:89-113`) reopens any closed descriptor among `0`, `1`, `2` on `/dev/null` before `main` runs. Every pipe or `/dev/null` descriptor opened by the runtime therefore has `fd >= 3`, preventing collisions with `dup2` targets `0`, `1`, `2`.
3. **Asymmetric pipe creation (`create_process_pipe`)**: The runtime MUST NOT reuse `crates/runtime/src/signal.rs:56-93`'s `create_nonblocking_cloexec_pipe`, because that sets `O_NONBLOCK` on **both** ends; if a child end carries `O_NONBLOCK`, `dup2` preserves the open file description's `O_NONBLOCK` flag on the child's `stdin`/`stdout`/`stderr`, causing standard tools to fail unexpectedly with `EAGAIN`. Instead, add a dedicated `create_process_pipe(parent_is_write: bool) -> Result<(c_int, c_int), IoErrKind>`:
   - **Linux**: `libc::pipe2(&mut fds, libc::O_CLOEXEC)` (atomic `FD_CLOEXEC` on both ends), then `fcntl(parent_fd, F_SETFL, O_NONBLOCK)` on **only the parent end**.
   - **macOS**: `libc::pipe(&mut fds)`, `fcntl(fd, F_SETFD, FD_CLOEXEC)` on both ends, then `fcntl(parent_fd, F_SETFL, O_NONBLOCK)` on **only the parent end**.
   - On any `fcntl` failure, close both ends immediately and return the mapped error.
4. **File actions and descriptor cleanup**:
   - Every runtime-opened descriptor in Typhoon (`fs.rs:113`, `net.rs`, `signal.rs:62/78`, `io.rs:746`, and our new pipes/`/dev/null`) carries `FD_CLOEXEC`. We intentionally do **not** set macOS-only `POSIX_SPAWN_CLOEXEC_DEFAULT`, so descriptor inheritance rules stay uniform across Linux and macOS. Descriptors opened by user C code via `@link` without `O_CLOEXEC` remain the C code's responsibility.
   - For each redirected standard stream (`target` in `0`, `1`, `2`) with child descriptor `child_fd` (`>= 3`):
     - `posix_spawn_file_actions_adddup2(&mut actions, child_fd, target)`: POSIX specifies that `dup2(child_fd, target)` when `child_fd != target` leaves `target` **without** `FD_CLOEXEC`, so the child receives blocking, open `0`/`1`/`2`.
     - `posix_spawn_file_actions_addclose(&mut actions, child_fd)` (and `addclose` for `parent_fd` as defense-in-depth alongside `FD_CLOEXEC`).
   - Immediately after `posix_spawnp` returns (whether `0` or error), the parent closes every `child_fd` and any `/dev/null` fd; on spawn error, the parent also closes every `parent_fd`.

### 4.6 `output()` I/O multiplexing, `EPIPE`, error cleanup, and OOM behavior

1. **Runtime-internal `poll(2)` loop**: Reuses `crates/runtime/src/blocking.rs:13-40` (`PollFd`, `NFds`, `poll`, `POLLIN`, `POLLOUT`, `MAX_WRITE_CHUNK`) directly—never touching `std.net.Poller` or spawning helper threads. Up to three active parent descriptors live in a stack-allocated `[PollFd; 3]`:
   - `stdin_fd` (present only when a non-empty `stdin` payload is configured): `events = POLLOUT`.
   - `stdout_fd` (present in `output()`): `events = POLLIN`.
   - `stderr_fd` (present in `output()`): `events = POLLIN`.
2. **Loop mechanics**: While `nfds > 0`:
   - Call `poll(fds.as_mut_ptr(), nfds as NFds, -1)`. If `< 0`: retry immediately on `EINTR`; on any other error, jump to error cleanup (#4).
   - **Writable `stdin_fd`** (`revents & (POLLOUT | POLLHUP | POLLERR) != 0`):
     - Write `&stdin_bytes[off..]` clamped to `crate::blocking::MAX_WRITE_CHUNK` (handles macOS `c_int::MAX - 1` write limit).
     - `n > 0`: advance `off += n`; if `off == stdin_bytes.len()`, close `stdin_fd` and remove it from the active set so the child sees EOF.
     - `EINTR` or `EAGAIN`/`EWOULDBLOCK`: continue looping.
     - **`EPIPE`**: **not an error.** The child closed stdin or exited without reading all input. Close `stdin_fd`, remove it from the active set, and keep draining `stdout_fd` and `stderr_fd` so the child's exit status and diagnostics are returned intact as `Ok(Output)`. *(Intentional simplification relative to `crates/driver/src/lib.rs:571-577`: the Rust driver returns `Err(BrokenPipe)` if `clang` exited with status `0` after closing `stdin` early, whereas `Command.output()` treats `EPIPE` on `stdin` uniformly as a normal early close, matching `crates/driver/src/lib.rs:736-744` and Unix tools such as `head` or `true` that legitimately exit `0` without consuming all input.)*
     - Any other write error: jump to error cleanup (#4).
   - **Readable `stdout_fd` / `stderr_fd`** (`revents & (POLLIN | POLLHUP | POLLERR) != 0`):
     - Read into a 64 KiB buffer (`crate::io::IO_CHUNK_SIZE`). Always call `read(2)` on `POLLHUP`—never close solely on `POLLHUP`, because Linux and macOS can report `POLLHUP` while unread bytes remain in the kernel pipe buffer!
     - `n > 0`: append `&chunk[..n]` to the respective `Vec<u8>` via checked `try_reserve` (#5).
     - `n == 0` (EOF): close the fd and remove it from the active set.
     - `EINTR` or `EAGAIN`/`EWOULDBLOCK`: continue looping.
     - Any other read error: jump to error cleanup (#4).
   - If `revents & POLLNVAL != 0` on any slot: jump to error cleanup (#4).
3. **Normal reaping**: Once all active parent descriptors are closed, reap the child with `waitpid(pid, &mut raw_status, 0)`, retrying on `EINTR`. If `waitpid` fails with any other error, return `Err(io_error_with_verb("run", IoErrKind::from_errno(errno), program_bytes))`.
4. **Error cleanup (zero-zombie guarantee)**: If `poll`, `read`, or a non-`EPIPE` `write` fails *after* `posix_spawnp` returned `0`:
   - Close all remaining open parent pipe descriptors.
   - Send `libc::kill(pid, libc::SIGKILL)` (ignoring `ESRCH` if the child already exited).
   - Loop `libc::waitpid(pid, &mut raw_status, 0)`, retrying on `EINTR` until it returns `pid` or `ECHILD`.
   - Restore `SIGINT` if `status()` installed a guard (§4.4 #2), then return the original `Err(IoError)`.
   No failure path can leave an unclosed pipe descriptor or a zombie child process.
5. **Large outputs and OOM behavior**: There is no artificial byte cap on captured `stdout` or `stderr` (compiler IR and diagnostic output may span tens of megabytes, matching `fs.read_bytes` and `io.read_stdin_bytes`). Buffer growth uses `Vec::try_reserve` (and checks that total length fits in `isize::MAX` / `i64::MAX`). On allocation failure or overflow, the runtime closes parent pipes, sends `kill(pid, SIGKILL)` + `waitpid` so no orphan child lingers, and calls `crate::out_of_memory()` (prints `panic: out of memory`, exits with status `101`, matching `RFC-0006` / `RFC-0009` / `RFC-0010`). On normal completion, each captured buffer is moved into a fresh `TyList` backed by `ty_alloc_atomic` (unscanned by Boehm GC) and the temporary `Vec<u8>` is dropped.

### 4.7 Error model and `IoError.not_found()`

1. **No new `IoErrKind` codes**: All `std.process`, `std.fs`, and `std.env` functions added by this RFC produce existing `IoErrKind` values (`1..=6`, `crates/runtime/src/io.rs:79-97`). Existing `std.fs` / `std.io` / `std.net` error kinds and messages are completely unchanged.
2. **Verb and message format (`RFC-0010` §4.11 #1)**: `<verb> <subject>: <reason>`, formatted by `crate::io::io_error_with_verb`:

| Operation | `<verb>` | `<subject>` | Example message |
|---|---|---|---|
| `Command.output` / `Command.status` | `run` | `program` | `run clang: not found` |
| `fs.create_dir_all` | `create_dir` | `path` | `create_dir /readonly/a: permission denied` |
| `fs.remove_file` | `remove` | `path` | `remove build/out: not found` |
| `fs.remove_dir_all` | `remove_dir` | `path` | `remove_dir /tmp/missing: not found` |
| `fs.make_temp_dir` | `make_temp_dir` | `prefix` (or resolved base dir on `mkdtemp` failure) | `make_temp_dir ../bad: other error` |
| `fs.canonicalize` | `canonicalize` | `path` | `canonicalize missing.c: not found` |
| `env.current_exe` | `current_exe` | `executable` | `current_exe executable: invalid UTF-8` |

3. **`errno` classification**: Uses `IoErrKind::from_errno` (`crates/runtime/src/io.rs:141-143`):
   - `ENOENT`, `ENOTDIR` → `NotFound` (`1`, `"not found"`)
   - `EACCES`, `EPERM` → `PermissionDenied` (`2`, `"permission denied"`) *(with macOS `unlink`-on-directory normalized to `IsADirectory`, §4.8 #2)*
   - `EISDIR` → `IsADirectory` (`3`, `"is a directory"`)
   - UTF-8 validation failures (`make_temp_dir`, `canonicalize`, `current_exe`) → `InvalidUtf8` (`4`, `"invalid UTF-8"`)
   - Everything else (`ENOMEM`, `EMFILE`, `ENFILE`, `E2BIG`, `ENOEXEC`, `ETXTBSY`, `ENAMETOOLONG`, `ENOTEMPTY`, invalid NUL/env/prefix/root inputs) → `Other` (`6`, `"other error"`)
4. **`std.io.IoError.not_found(self) -> bool` (`Targets::Both`, PR B)**:
   - Exact counterpart to `RFC-0013`'s `IoError.would_block(self) -> bool`.
   - Returns `True` iff `TyIoError.kind == 1` (`IoErrKind::NotFound`), and `False` otherwise—working uniformly on errors from `std.process`, `std.fs`, `std.io`, and `std.net`.
   - Lowered **inline** in both backends (relying on `const _: () = assert!(offset_of!(TyIoError, kind) == 0);` already asserted in `crates/runtime/src/net.rs:33`):
     - LLVM (`crates/codegen/src/emit/result.rs`): `load i64, ptr %err, align 8` + `icmp eq i64 %kind, 1` (2 instructions).
     - WebAssembly (`crates/codegen-wasm/src/emit/result.rs`): `i64.load offset=0`, `i64.const 1`, `i64.eq` (3 instructions).
   - Adds **zero** runtime exports and **+0 B** to `typhoon_rt.wasm`.

### 4.8 Driver filesystem and environment primitives (PR B, `Targets::NativeOnly`)

Every `std.fs` function below flushes pending stdout via `ty_rt_flush_stdout()` before touching the filesystem (`RFC-0010` §4.2 #8), rejects empty or NUL-containing paths via `is_valid_fs_path` (`crates/runtime/src/fs.rs:29`) with `IoErrKind::NotFound`, and calls `libc` directly under `#[cfg(unix)]` (matching `fs.rs:237-238, 324-325` to minimize staticlib size).

1. **`std.fs.create_dir_all(path: str) -> Result<None, io.IoError>`**:
   - Uses the Rust `std::fs::create_dir_all` algorithm (top-down fallback rather than shortest-prefix `mkdir`):
     1. Strip trailing `'/'` characters (preserving `"/"` if all slashes). If the normalized path is `"/"` or `"."`, return `Ok(None)` immediately.
     2. Attempt `libc::mkdir(p, 0o777)` (masked by process `umask`, retrying `EINTR`). If it returns `0`, return `Ok(None)`.
     3. If `mkdir` fails with `ENOENT`: split off the last path component to obtain `parent` (if `parent` is empty or unchanged, return `Err(NotFound)`), create `parent` first (iteratively using an explicit stack of missing suffixes so arbitrarily deep paths do not risk C-stack overflow), and retry `libc::mkdir(p, 0o777)`.
     4. If `mkdir` fails with **any** error (not just `EEXIST`—also covering `EACCES`, `EROFS`, `EPERM`, or `EISDIR` that NFS/autofs/read-only ancestor mounts may return for an already-existing directory): call `libc::stat(p, &mut st)` (following symlinks). If `stat` succeeds and `S_ISDIR(st.st_mode)`, return `Ok(None)`.
     5. Otherwise return the original `mkdir` `errno` mapped via `IoErrKind::from_errno` (verb `"create_dir"`, subject `path`):
        - Creating `file.txt/sub` where `file.txt` is a regular file fails with `ENOTDIR` → `IoErrKind::NotFound` (`not_found() == True`).
        - Creating `file.txt` where `file.txt` already exists as a regular file fails with `EEXIST`, `stat` sees non-directory → `IoErrKind::Other` (`not_found() == False`).
2. **`std.fs.remove_file(path: str) -> Result<None, io.IoError>`**:
   - Calls `libc::unlink(c_path)` directly (does **not** follow symlinks: removes a symlink itself without affecting its target).
   - **Linux/macOS directory-error normalization**: Removing a directory with `unlink(2)` returns `EISDIR` on Linux (`IoErrKind::IsADirectory`) but `EPERM` on macOS (`IoErrKind::PermissionDenied`). When `unlink` fails with `EPERM` on macOS, the runtime checks `libc::lstat(c_path, &mut st)`: if `S_ISDIR(st.st_mode)`, it maps the error to `IoErrKind::IsADirectory` (`remove <path>: is a directory`) so both OSes report the exact same kind and message.
3. **`std.fs.remove_dir_all(path: str) -> Result<None, io.IoError>`**:
   - **Security invariant and scope**: Neither the **final path component** nor any **descendant** entry is ever dereferenced through a symlink (intermediate directory components in `parent` are resolved normally by POSIX).
   - **Path normalization and root/dot guard (pure helper)**: Before any syscall, strip all trailing `'/'` characters from `path` to produce `p`. **All** subsequent syscalls operate on `p` (never raw `path`, preventing POSIX trailing-slash symlink dereference on `"link/"` or `"rootlink/"`!):
     - If `p` is empty (meaning `path` consisted solely of `'/'` characters such as `"/"` or `"///"`), return `Err(io_error_with_verb("remove_dir", IoErrKind::Other, path))` immediately.
     - Split `p` at the last `'/'` into `(parent, base)`: if `'/'` is absent, `parent = "."` and `base = p`; if the last `'/'` is at index `0`, `parent = "/"` and `base = &p[1..]`; otherwise `parent = &p[..idx]` and `base = &p[idx + 1..]`.
     - If `base` is `"."` or `".."` (covering `"."`, `".."`, `"sub/."`, `"sub/.."`), return `Err(io_error_with_verb("remove_dir", IoErrKind::Other, path))` immediately. (This normalization + guard lives in a pure function unit-tested directly without touching disk, §4.11 #1.)
   - **Parent-descriptor top-level dispatch (TOCTOU-free, with `-wx` parent fallback)**:
     - Open `parent` with `libc::open(c_parent, O_RDONLY | O_DIRECTORY | O_CLOEXEC)` → `pfd` (closed on every exit path). Note: opening `parent` with `O_RDONLY` requires read permission on `parent`, so a write/search-only (`-wx`, e.g. `0333`/`0733`) dropbox parent would return `EACCES`. Implementations may therefore open `parent` with `O_PATH | O_DIRECTORY | O_CLOEXEC` on Linux (requiring only search permission), or fall back on `EACCES` to `libc::AT_FDCWD` paired with the already-trailing-slash-stripped path `p` (still preventing trailing-slash symlink dereference on the final component and preserving full `openat(O_NOFOLLOW | O_DIRECTORY)` protection for all descendants).
     - Inspect `base` (or `p` on `AT_FDCWD` fallback) via `libc::fstatat(pfd, c_target, &mut st, libc::AT_SYMLINK_NOFOLLOW)`:
       - On error: return `Err(io_error_with_verb("remove_dir", IoErrKind::from_errno(errno), path))` (so missing paths yield `NotFound`, matching Rust `std::fs::remove_dir_all`; callers wanting idempotent cleanup check `err.not_found()`).
       - If `S_ISLNK(st.st_mode)`: call `libc::unlinkat(pfd, c_target, 0)` and return `Ok(None)` (or mapped error). **Never** descend into a symlinked directory—even when the caller passed `"link/"` or `"link//"`!
       - If not `S_ISDIR(st.st_mode)` (e.g., regular file or FIFO): return `Err(io_error_with_verb("remove_dir", IoErrKind::Other, path))` (explicitly `Other` rather than `NotFound`, so `err.not_found()` is `True` only when the path does not exist).
   - **Iterative, TOCTOU-safe tree removal (`openat` + `O_NOFOLLOW | O_DIRECTORY` + `unlinkat`)**:
     - Open the target directory via `libc::openat(pfd, c_target, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` → `root_fd` (if swapped to a symlink after `fstatat`, `ELOOP` / `ENOTDIR` aborts safely without following it).
     - Drain the directory tree using an **explicit heap-allocated directory stack** (`Vec<DirFrame>`) instead of C-stack recursion so deep directory trees on systems with large `RLIMIT_NOFILE` (e.g., `1_048_576` in Linux containers) never cause a stack overflow; if `openat` hits `EMFILE`, return `Err(IoError)` (`Other`) cleanly without panicking.
     - For each frame `(dirfd, dirp)`:
       - Wrap `dirfd` with `libc::fdopendir(dirfd)`; if `fdopendir` returns `NULL`, explicitly `libc::close(dirfd)` before returning `Err` (since `fdopendir` takes ownership only on success).
       - Iterate entries via `libc::readdir` (resetting `errno = 0` before each call, skipping `"."` and `".."`):
         - Call `libc::fstatat(dirfd, name, &mut child_st, libc::AT_SYMLINK_NOFOLLOW)`:
           - If `S_ISDIR(child_st.st_mode)`: push child `openat(dirfd, name, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` onto the stack; when that child's `readdir` pass finishes, remove it from its parent via `libc::unlinkat(parent_fd, name, libc::AT_REMOVEDIR)`.
           - For every other type—regular files, **symlinks (including symlinks to directories)**, FIFOs, sockets: call `libc::unlinkat(dirfd, name, 0)`.
       - **Frame lifetime and `ENOTEMPTY` `rewinddir` retry (macOS APFS/HFS+ and NFS)**: On filesystems where unlinking entries while iterating a `DIR*` can skip entries (notably macOS APFS/HFS+ and some NFS mounts), `unlinkat(..., AT_REMOVEDIR)` can fail with `ENOTEMPTY` after a pass that removed entries. Keep each directory frame's `DIR*` open until its `unlinkat(..., AT_REMOVEDIR)` succeeds: whenever `unlinkat(..., AT_REMOVEDIR)` fails with `ENOTEMPTY` after at least one entry was removed in that pass, call `libc::rewinddir(dirp)` and rescan until removal succeeds or a pass makes no progress. Only after `unlinkat(..., AT_REMOVEDIR)` succeeds is `libc::closedir(dirp)` called (on any error path, unwind and `closedir` all remaining frames on the stack).
     - Finally remove the empty top-level directory via `libc::unlinkat(pfd, c_target, libc::AT_REMOVEDIR)` (retrying `rewinddir` on the root frame if `ENOTEMPTY` after progress, then closing the root frame and `pfd`).
4. **`std.fs.make_temp_dir(prefix: str) -> Result<str, io.IoError>`**:
   - **Strict `prefix` validation**: `prefix` may be empty (`""`), and MUST NOT contain `'/'`, `'\0'`, or the substring `".."`. Any violating `prefix` is rejected before touching the filesystem with `Err(io_error_with_verb("make_temp_dir", IoErrKind::Other, prefix_bytes))`.
   - **Base directory selection**: Read `libc::getenv(c"TMPDIR")`.
     - If unset or empty, use `b"/tmp"`.
     - Otherwise, validate the `TMPDIR` bytes as UTF-8 **before** calling `mkdtemp`; if invalid UTF-8, return `Err(io_error_with_verb("make_temp_dir", IoErrKind::InvalidUtf8, prefix_bytes))` without creating any directory on disk. (If `TMPDIR` is set to a relative path, `make_temp_dir` creates the directory under that relative path and returns a relative path without canonicalizing.)
     - Trim trailing `'/'` characters from the base directory (preserving `b"/"` if `TMPDIR` consists solely of `'/'`).
   - **Atomic creation (`0700`)**: Construct NUL-terminated template: if `base == b"/"`, use `"/<prefix>XXXXXX\0"` (avoiding a double leading slash `"//"`), otherwise `"<base>/<prefix>XXXXXX\0"`. Call `libc::mkdtemp(template.as_mut_ptr())`. `mkdtemp(3)` atomically generates a unique name and creates the directory with mode **`0700`** (owner-only permissions, eliminating symlink-squatting races in shared `/tmp`).
   - On failure (`NULL`), return `Err(io_error_with_verb("make_temp_dir", IoErrKind::from_errno(errno), base_bytes))`. On success, return the resulting path as `Ok(str)`.
5. **`std.fs.canonicalize(path: str) -> Result<str, io.IoError>`**:
   - Flushes stdout (`ty_rt_flush_stdout()`) and rejects empty or NUL-containing paths via `is_valid_fs_path` with `IoErrKind::NotFound` (verb `"canonicalize"`).
   - Calls `libc::realpath(c_path.as_ptr().cast(), std::ptr::null_mut())`. On `NULL`, returns `Err(io_error_with_verb("canonicalize", IoErrKind::from_errno(errno), path))`.
   - Copies the returned NUL-terminated bytes, unconditionally frees the `malloc`'d buffer via `libc::free`, and validates UTF-8 via `crate::str_build::str_from_utf8` (non-UTF-8 returns `IoErrKind::InvalidUtf8`).
   - Satisfies `RFC-0007` §4.4 #2 `@link` symlink deduplication in the self-hosted `driver` (§2).
6. **`std.env.current_exe() -> Result<str, io.IoError>`**:
   - **Linux**: Calls `libc::readlink(c"/proc/self/exe", buf, cap)` in a doubling loop (starting at 256 bytes, capped at 64 KiB; if `n == cap` still fills the cap, return `Other`). Note: if the running executable was unlinked after launch, Linux returns the path suffixed with `" (deleted)"` (matching kernel behavior and Rust `std::env::current_exe`).
   - **macOS**: Declares `extern "C" { fn _NSGetExecutablePath(buf: *mut c_char, bufsize: *mut u32) -> c_int; }` (from `libSystem`, already linked in every macOS binary). Calls with a 1024-byte buffer; if it returns `-1`, resizes to the updated `bufsize` and retries once. Strips the trailing NUL, then resolves relative segments and symlinks via `libc::realpath(raw_ptr, null)` (freeing the `malloc`'d result with `libc::free`) so macOS returns an absolute, symlink-resolved path matching Linux's `/proc/self/exe`. If `realpath` fails (for instance, if the binary was unlinked after launch), falls back to the raw `_NSGetExecutablePath` bytes.
   - **UTF-8 validation**: Validates the path bytes with `crate::str_build::str_from_utf8`; non-UTF-8 executable paths return `Err(io_error_with_verb("current_exe", IoErrKind::InvalidUtf8, b"executable"))`. OS errors map via `IoErrKind::from_errno` with subject `b"executable"`.

### 4.9 Mixed-target native-only classification, WebAssembly, and Playground

1. **Mixed-target modules stay importable on WebAssembly**:
   - `std.process` retains `exit` (`Targets::Both`), `std.fs` retains its 8 existing items (`Targets::Both`), and `std.env` retains `args` and `get` (`Targets::Both`).
   - `is_native_only_module(path)` (`crates/sema/src/stdlib.rs:441-443`) returns `true` only when *every* item in `path` is `Targets::NativeOnly`. Consequently, `import std.process;`, `import std.fs;`, and `import std.env;` remain valid on WebAssembly—existing portable programs using `process.exit`, `fs.read_text`, or `env.get` experience **zero** behavior or diagnostic change.
2. **Closing the mixed-target opaque-type gap in `sema`**:
   - Today, `crates/sema/src/modules/qualify.rs:565-574` records `NativeOnlyUse` for item imports (`import std.process.Command;`) and free-function calls (`process.command(...)`), while `std.net` relies on `import std.net;` itself being native-only to catch unused helper functions like `fn f(s: net.TcpStream)`.
   - Because `import std.process;` is **not** native-only, a dead helper function `fn helper(c: process.Command) { c.arg("x"); }` (never calling `process.command`) would slip past `qualify.rs` unless type references and opaque method calls are also tracked!
   - **Normative rule**: PR A extends native-only tracking in two places:
     1. In `crates/sema/src/modules/qualify.rs` (`fn ty` / `resolve` for qualified type paths `alias.Type`), whenever a type path resolves to a virtual `StdItem` with `targets == Targets::NativeOnly` (such as `process.Command`, `process.Output`, `process.ExitStatus`), record a `NativeOnlyUse` (`kind: StdVirtual`, `source: item.module.to_string()`, `form: NativeOnlyForm::TypeRef`). Importantly, this check runs unconditionally for **all** type annotations—**not** gated on `in_fn_body`—so function parameter/return signatures, struct fields, and generic type arguments are all captured. Update the exhaustive label `match` in `crates/codegen-wasm/src/lib.rs:155-169` with `(StdVirtual | StdSource, NativeOnlyForm::TypeRef) => "native-only standard library type"`.
     2. In `crates/sema/src/stdlib.rs` (`check_opaque_method`), whenever `kind` is a native-only opaque type (`Command`, `Output`, `ExitStatus`, and symmetrically `std.net`'s four types), record a `NativeOnlyUse` (`kind: StdVirtual`, `source: func.module().to_string()`, `form: NativeOnlyForm::Call`), using the opaque type's canonical owning module (`"std.process"` or `"std.net"`).
   - Every reference to a native-only item—module import (if all-native), item import, type annotation, free-function call, or opaque method call, including inside uninstantiated generics, struct fields, and unreachable functions—is therefore rejected at compile time on WebAssembly and in the playground.
3. **Diagnostic help text (`crates/codegen-wasm/src/lib.rs:107-146`)**:
   - Add dedicated arms to `native_only_help` so mixed-target modules never emit the misleading generic message `` `std.fs` cannot run on WebAssembly``:
     - `"std.process"` CLI: ``subprocesses cannot be started in a WebAssembly program; build a native binary with `typhoon build <entry>` ``
     - `"std.process"` Playground: `the playground runs WebAssembly; use the command-line compiler to run subprocesses`
     - `"std.fs"` CLI: ``this `std.fs` function is only available on the native target; build a native binary with `typhoon build <entry>` ``
     - `"std.fs"` Playground: ``the playground runs WebAssembly; use the command-line compiler for native `std.fs` operations``
     - `"std.env"` CLI: ``this `std.env` function is only available on the native target; build a native binary with `typhoon build <entry>` ``
     - `"std.env"` Playground: ``the playground runs WebAssembly; use the command-line compiler for native `std.env` operations``
4. **Wasm lowering (`crates/codegen-wasm/src/emit/result.rs`)**:
   - `StdFn::IoErrorNotFound` lowers inline (`i64.load offset=0`, `i64.const 1`, `i64.eq`).
   - All new native-only `StdFn` variants (`Process(_)`, `FsCreateDirAll`, `FsRemoveFile`, `FsRemoveDirAll`, `FsMakeTempDir`, `FsCanonicalize`, `EnvCurrentExe`) route to `self.record_native_only_std_error(std_fn, ty)` (matching `Signal*` and `Net(_)` at `crates/codegen-wasm/src/emit/result.rs:431-435`).
   - `crates/codegen-wasm/src/layout.rs` already treats every `Type::Opaque(_)` as an `i32` pointer, requiring zero layout changes.

### 4.10 Runtime ABI, zero-diff invariant, and binary size costs

1. **GC layouts (native only, zero OS descriptors stored)**:
   - `TyCommand` (`ty_alloc`, GC-traced): holds `program: *mut u8` (`str`), `args: *mut TyList` (or traced internal byte-slice list), `stdin_set: u8`, `stdin_is_str: u8`, `stdin_data: *mut u8` (either immutable `str` or atomic-copied `bytes` snapshot), `inherit_env: u8`, `env_names: *mut TyList`, `env_vals: *mut TyList`. All child pointers are traced by Boehm GC so no `Command` fields can be collected while `Command` is live, and no OS resources exist outside an active `output()`/`status()` call.
   - `TyOutput` (`ty_alloc`, GC-traced): `{ status: *mut TyExitStatus, stdout: *mut TyList, stderr: *mut TyList }`.
   - `TyExitStatus` (`ty_alloc_atomic`, pointer-free): `{ raw_status: i32 }` (the raw POSIX wait status from `waitpid`, decoded by `WIFEXITED`/`WEXITSTATUS`/`WIFSIGNALED`/`WTERMSIG`).
2. **Native-only C-ABI runtime symbols** (all placed behind `#[cfg(not(target_arch = "wasm32"))]` / `#[cfg(unix)]`; fallible payload calls use `*out` returning `null` on `Ok` or `TyIoError*` on `Err`, and `Result<None, IoError>` calls omit `out`, matching `RFC-0010` §4.12 #3 and `RFC-0013` §4.9 #2):

| Symbol | C-ABI signature | PR | Behavior |
|---|---|---|---|
| `ty_process_command` | `(program: ptr) -> ptr` | A | Allocates `TyCommand*`. |
| `ty_process_cmd_arg` | `(cmd: ptr, data: ptr, len: i64) -> ptr` | A | Appends byte snapshot of `bytes \| str`; returns `cmd`. |
| `ty_process_cmd_args` | `(cmd: ptr, items: ptr) -> ptr` | A | Appends every `str` in `items`; returns `cmd`. |
| `ty_process_cmd_stdin` | `(cmd: ptr, val: ptr, is_str: i8) -> ptr` | A | Sets/replaces `stdin` payload (retains base `str` GC pointer if `is_str == 1`, copies `bytes` snapshot if `0`); returns `cmd`. |
| `ty_process_cmd_env` | `(cmd: ptr, name: ptr, val: ptr) -> ptr` | A | Sets/overrides `name = val`; returns `cmd`. |
| `ty_process_cmd_env_clear` | `(cmd: ptr) -> ptr` | A | Clears inherited env and prior overrides; returns `cmd`. |
| `ty_process_cmd_output` | `(cmd: ptr, out: ptr) -> ptr` | A | Validates, flushes stdout, spawns, polls, reaps; `*out = TyOutput*`. |
| `ty_process_cmd_status` | `(cmd: ptr, out: ptr) -> ptr` | A | Validates, flushes stdout, guards `SIGINT`, spawns, optional stdin poll, reaps; `*out = TyExitStatus*`. |
| `ty_process_output_status` | `(o: ptr) -> ptr` | A | Returns `(*o).status`. |
| `ty_process_output_stdout` | `(o: ptr) -> ptr` | A | Returns fresh `bytes` copy of captured `stdout`. |
| `ty_process_output_stderr` | `(o: ptr) -> ptr` | A | Returns fresh `bytes` copy of captured `stderr`. |
| `ty_process_status_code` | `(st: ptr) -> i64` | A | Returns `WEXITSTATUS(raw)` (`0..=255`) if `WIFEXITED`, or `-1` for `None`; LLVM codegen packs `{ i8, i64 }` directly in registers from `icmp sge %v, 0`. |
| `ty_process_status_signal` | `(st: ptr) -> i64` | A | Returns `WTERMSIG(raw)` (`>= 1`) if `WIFSIGNALED`, or `-1` for `None`; LLVM codegen packs `{ i8, i64 }` directly in registers from `icmp sge %v, 0`. |
| `ty_process_status_success` | `(st: ptr) -> i8` | A | `1` iff `WIFEXITED && WEXITSTATUS == 0`. |
| `ty_process_status_exit_code` | `(st: ptr) -> i64` | A | Normal code or `128 + sig` (clamped to `0..=255`). |
| `ty_fs_create_dir_all` | `(path: ptr) -> ptr` | B | Flushes stdout; top-down `mkdir` + parent fallback + `stat(S_ISDIR)` (§4.8 #1); returns `null` or `TyIoError*`. |
| `ty_fs_remove_file` | `(path: ptr) -> ptr` | B | Flushes stdout; `unlink` (macOS `EPERM` dir → `IsADirectory`); returns `null` or `TyIoError*`. |
| `ty_fs_remove_dir_all` | `(path: ptr) -> ptr` | B | Flushes stdout; strip trailing `/`, root/dot guard, parent-fd `fstatat` + `openat(O_NOFOLLOW)` + heap-stack `unlinkat`; returns `null` or `TyIoError*`. |
| `ty_fs_make_temp_dir` | `(prefix: ptr, out: ptr) -> ptr` | B | Flushes stdout; prefix + `$TMPDIR` validation, `mkdtemp` `0700`; `*out = str`. |
| `ty_fs_canonicalize` | `(path: ptr, out: ptr) -> ptr` | B | Flushes stdout; `realpath` + `free` + UTF-8 check; `*out = str`. |
| `ty_env_current_exe` | `(out: ptr) -> ptr` | B | `/proc/self/exe` or `_NSGetExecutablePath` + `realpath`; `*out = str`. |

3. **Zero-diff invariant**:
   - Programs not calling any new item emit **byte-identical LLVM IR** and **byte-identical user `.wasm`** (lazy runtime `declare`s, unchanged entry points, zero new `codegen-wasm/src/rt.rs` variants).
   - **`typhoon_rt.wasm`**: Adds **+0 B** with **unchanged export table and unchanged function bodies**. To preserve full byte-for-byte identity without shifting Rust panic `Location` line numbers inside wasm-compiled modules (`RFC-0013` §7 #3), all new native runtime code lives in dedicated `#[cfg(not(target_arch = "wasm32"))]` modules (`process_spawn.rs`, `fs_native.rs`, `env_native.rs`) whose `mod` declarations are appended at the **end** of `crates/runtime/src/lib.rs` after `mod net;`, and the `const _: () = assert!(offset_of!(TyIoError, kind) == 0);` check remains inside native-only code (never moved into wasm-compiled `io.rs`).
   - **`loader.js` & playground**: Zero changes to `loader.js` or host imports; playground only gains updated compile-time help messages via `native_only_help` (§4.9 #3).
   - **Single binary & size**: Zero new crates and zero new dynamic libraries (`deps::check_binary_deps` and `bench/compile_time.py --check` unchanged). Because `libtyphoon_runtime.a` is linked without `--gc-sections` (`RFC-0010` §4.17 #6), native binary size may increase modestly (estimated +10–25 KB across PR A + PR B, measured and reported in §7).

### 4.11 Testing strategy and Linux/macOS parity

All new golden cases use `RFC-0015` `;` terminators and carry the active `CURRENT_MILESTONE` (`crates/driver/tests/golden.rs`) so CI reports **`0 ignored`**. Because the golden harness clears `PATH` (`RFC-0010` §4.15), golden tests invoke `/bin/sh` with POSIX shell builtins (`echo`, `printf`, `exit`, `kill`, `cat` avoided unless absolute or builtin `read`/`while`) so they behave identically on macOS and Linux.

1. **Golden tests (`tests/run/`, `tests/fail/`)**:
   - **`tests/run/` (PR A, `# wasm: error only available on the native target`)**: basic `output()` capturing stdout + stderr; `stdin` piped into `/bin/sh` (`read line; printf ...`); empty `stdin` vs unset `stdin` immediate EOF; `env_clear()` + `env(...)` override & last-write-wins; `Command` reuse across two `output()` calls; `Command.arg(b"...")` with `bytes`; `ExitStatus` normal exit (`0`, `42`) and signal death (`kill -TERM $$` → `code() is None`, `signal() == 15`, `exit_code() == 143`, `success() == False`); missing binary returning `Err` (`run /no/such/bin: not found`); invalid inputs (empty program, NUL in program/arg/env, `=` in env name) returning `Err`; dead helper function referencing `process.Command` or calling `c.arg(...)` still rejected on wasm (§4.9 #2).
   - **`tests/run/` (PR B, `# wasm: error only available on the native target`)**: `create_dir_all` (nested + idempotent + existing regular file `file.txt` returning `Other` with `not_found() == False` + non-directory parent `file.txt/sub` returning `NotFound` with `not_found() == True`); `remove_file` (file + missing `not_found()` + directory `is a directory`); `remove_dir_all` (nested tree + missing `not_found()` + fixture-scoped `sub/.` and `sub/..` rejected — **never** calling `remove_dir_all("/")`, `"."`, or `".."` in golden tests!); `make_temp_dir` (valid prefix + invalid `/` and `..` prefix rejected); `fs.canonicalize` (deterministic assertions—comparing `fs.canonicalize("file") == fs.canonicalize("./sub/../file")` and `endswith("/file")`, never hardcoding random temp paths or macOS `/private/var`, plus missing path returning `not_found()`); `env.current_exe()` returning a path where `fs.is_file(exe)` is `True`.
   - **`tests/run/` (PR B, portable native + `wasmtime`)**: `IoError.not_found()` returning `True` on `fs.read_text("missing.txt")` and `False` on `fs.read_text(".")` (`is a directory`) on both native and `wasmtime`.
   - **`tests/fail/`**: Constructing `Command`/`Output`/`ExitStatus`; comparing `ExitStatus == ExitStatus`; `impl process.Command`; unused `Result` on `output()`, `status()`, `create_dir_all`, `remove_file`, `remove_dir_all`, `make_temp_dir`, `canonicalize`, `current_exe`; wrong argument type on `Command.arg(1)` / `Command.stdin(1)`.
2. **Runtime unit tests & driver integration tests (`crates/runtime`, `crates/driver/tests/process.rs`, `fs_native.rs`)**:
   - **Pure-function unit tests for dangerous `remove_dir_all` paths (`crates/runtime`)**: Test the pure path normalization and guard helper against `"/"`, `"///"`, `"."`, `".."`, `"./"`, `"../"`, `"a/."`, `"a/.."`, `""`, and NUL paths with **zero filesystem I/O**, eliminating any risk that a regression wipes host or sibling test directories.
   - **Deadlock stress test**: Simultaneously pipe ≥ 1 MiB into `stdin` while the child writes ≥ 1 MiB to `stdout` and ≥ 1 MiB to `stderr` (exceeding OS pipe buffers by >16×), verifying byte-exact output and no hang under a strict timeout.
   - **`SIGPIPE` restoration**: Child writes to a closed pipe (e.g., `/bin/sh` pipeline) and dies by `SIGPIPE` (`signal() == 13`) rather than ignoring it.
   - **FD hygiene**: Parent opens a specific runtime descriptor (e.g. a `std.net.TcpListener` or runtime pipe whose fd number `N` is known), spawns a child that probes that exact fd number `N` (e.g. `fcntl(N, F_GETFD)` / `sh -c "exec >&N"` failing with `EBADF`), verifying the runtime descriptor is not inherited—without assuming no external harness/jobserver fds exist above `2`.
   - **Pre-spawn stdout flush**: Parent prints without flushing, then runs `status()` child that prints; verify parent output appears first in captured stdout.
   - **`EPIPE` on `stdin`**: Child exits immediately without reading 1 MiB of `stdin`, writing a diagnostic to `stderr`; verify `output()` returns `Ok(Output)` with the diagnostic intact (not `Err`).
   - **`status()` `SIGINT` handling**: Test `status()` under `SIG_DFL` (child receives `SIGINT` and parent returns `signal() == SIGINT`), `SIG_IGN` (child inherits ignored `SIGINT`), and after `signal.catch_shutdown()` (parent records shutdown requested while child resets to `SIG_DFL`).
   - **`PATH` lookup vs child `env("PATH", ...)`**: Verify on both Linux and macOS that overriding `PATH` via `cmd.env("PATH", "/nonexistent")` or `cmd.env_clear()` passes the child `PATH` to the child while still resolving the bare program name using the parent's `PATH`.
   - **Symlink safety in `remove_dir_all` and `canonicalize`**: Create a target directory containing a sentinel file, place a symlink `link` to that target both *as* the top-level argument (`"link"`, `"link/"`, and `"link//"`) and *inside* a directory tree passed to `remove_dir_all`; assert the symlink is removed while the target directory and sentinel file remain completely untouched! Also test `fs.canonicalize` resolving symlinks so symlink and target produce identical canonical strings.
   - **`make_temp_dir` permissions**: Assert the created directory has POSIX mode `0700` (`st_mode & 0o777 == 0o700`), lives under `$TMPDIR` when set, handles `$TMPDIR="/"` without double slashes, and falls back to `/tmp` when unset.
   - **GC stress**: Run the native golden and process tests under `TYPHOON_GC_STRESS=16,poison`.
3. **Linux vs. macOS differences** (verified on both CI OSes):

| Area | Linux | macOS | Normalization |
|---|---|---|---|
| `posix_spawnp` exec failure | Direct return code on glibc ≥ 2.24 / musl ≥ 1.1.24 (§7) | Kernel `__posix_spawn`, always direct return code | Map `rc != 0` directly via `IoErrKind::from_errno(rc)`. |
| `posix_spawnp` `ENOEXEC` & non-searchable `PATH` dir | `ENOEXEC` → `Other`; non-searchable (`000`) dir in `PATH` → `EACCES` (`PermissionDenied`, glibc) | Bare-name `ENOEXEC` falls back to `/bin/sh`; non-searchable dir in `PATH` → `ENOENT` (`NotFound`) | Documented OS difference; verified in §7 #3. |
| `CLOEXEC` pipe creation | Atomic `pipe2(O_CLOEXEC)` + `fcntl(O_NONBLOCK)` on parent end | `pipe` + `fcntl(FD_CLOEXEC)` both ends + `fcntl(O_NONBLOCK)` on parent end | Dedicated `create_process_pipe` helper (§4.5 #3). |
| `poll` `POLLHUP` on pipe EOF | May set `POLLIN \| POLLHUP` with unread bytes | May set `POLLHUP` alone with unread bytes | Always `read()` until `0`; never close on `POLLHUP` alone (§4.6 #2). |
| `write(2)` max chunk | `isize::MAX` | `c_int::MAX - 1` (`EINVAL` above `INT_MAX`) | Reuse `crate::blocking::MAX_WRITE_CHUNK`. |
| `unlink` on directory | `EISDIR` (`IsADirectory`) | `EPERM` (`PermissionDenied`) | On macOS `EPERM`, check `lstat(S_ISDIR)` → `IsADirectory` (§4.8 #2). |
| `remove_dir_all` `readdir` + `unlinkat` | Local filesystems single-pass; NFS may skip entries → `ENOTEMPTY` | APFS/HFS+ unlinking during iteration can skip entries → `ENOTEMPTY` | Uniformly keep frame open until `unlinkat(AT_REMOVEDIR)` succeeds and retry with `rewinddir` while progress is made (§4.8 #3). |
| `current_exe` | `readlink("/proc/self/exe")` (may carry `" (deleted)"` if unlinked) | `_NSGetExecutablePath` + `realpath` | Both return absolute symlink-resolved UTF-8 `str` (§4.8 #6). |

### 4.12 Implementation plan

Estimated total size: **~1.5–2.0k non-test Rust lines**, split into two **independent, parallelizable PRs** once this RFC is accepted:

1. **PR A — `std.process` subprocess execution (M-small, ~1.1–1.4k non-test lines)**:
   - `crates/sema`: add `OpaqueKind::{Command, Output, ExitStatus}`, `crates/sema/src/stdlib/process.rs` (`ProcessFn`, signatures, opaque method lookup), `STD_ITEMS` rows (`Targets::NativeOnly`), and mixed-target native-only type-reference/method tracking in `qualify.rs` (unconditional `fn ty`, not `in_fn_body`) and `stdlib.rs` (§4.9 #2).
   - `crates/codegen` & `crates/codegen-wasm`: LLVM lowering for `StdFn::Process(_)`; wasm native-only rejection arms, `NativeOnlyForm::TypeRef` label, and `"std.process"` `native_only_help` messages.
   - `crates/runtime`: native-only `process_spawn.rs` appended after `mod net;` in `lib.rs` (`posix_spawnp`, `create_process_pipe`, `poll` loop, `SIGINT` guard, `waitpid`, error reaping).
   - Tests & docs: golden cases (`tests/run/`, `tests/fail/`), `crates/driver/tests/process.rs`, runtime unit tests, and `docs/DESIGN.md` updates.
2. **PR B — Driver filesystem/environment primitives + `IoError.not_found()` (S, ~400–550 non-test lines)**:
   - `crates/sema`: add `StdFn::{IoErrorNotFound, FsCreateDirAll, FsRemoveFile, FsRemoveDirAll, FsMakeTempDir, FsCanonicalize, EnvCurrentExe}` and `STD_ITEMS` rows (`Targets::NativeOnly`).
   - `crates/codegen` & `crates/codegen-wasm`: inline `IoError.not_found()` (`kind == 1`) on both backends; LLVM lowering for the 6 native-only functions; wasm native-only rejection arms and `"std.fs"` / `"std.env"` `native_only_help` messages.
   - `crates/runtime`: native-only `fs_native.rs` (`create_dir_all`, `remove_file`, `remove_dir_all`, `make_temp_dir`, `canonicalize`) and `env_native.rs` (`current_exe`), appended after `mod net;` in `lib.rs`.
   - Tests & docs: golden cases (including portable `IoError.not_found()`), pure-function unit tests for dangerous `remove_dir_all` paths, `crates/driver/tests/fs_native.rs`, and `docs/DESIGN.md` updates.

### 4.13 Relationships to other RFCs, non-goals, and future possibilities

- **Relationships**: Fulfills the promises left in `RFC-0010` §4.1 #3 (`std.process` subprocesses), §4.4 #4 (`SIGPIPE` restoration), §4.5 #8 (`typhoon run` `SIGINT` / empty mask / `128 + n`), §4.18 #5 (explicit child env), and §4.19 (directory creation and file/directory removal); preserves `RFC-0007` §4.4 #2 `@link` symlink deduplication via `fs.canonicalize`. Respects `RFC-0012` §4.2 #3 (no hybrid modules) and mirrors `RFC-0013`'s virtual opaque types, inline `IoError` predicate, and +0 B `typhoon_rt.wasm` invariant.
- **Explicit non-goals (out of scope for this RFC)**:
  - Automatic scratch-directory cleanup (`Drop`): Typhoon has no destructors; the self-hosted `driver` in `B4` cleans up scratch directories explicitly on exit paths (§3.3).
  - Compilation memory cap (`crates/cli/src/memory.rs`): Rust's `Capped` global allocator does not carry over to Boehm GC; self-hosted memory capping belongs to `B4`.
  - Streaming child I/O (`spawn()` / `Child`), process groups, PTYs, `Command.cwd`, `env.current_dir()`, `env.vars()`, and Windows support.
- **Future additive extensions**:
  - `Command.cwd(path: str) -> Command` once `posix_spawn_file_actions_addchdir_np` (glibc ≥ 2.29, macOS ≥ 10.15) is declared on Apple targets and minimum OS floors are established.
  - `Command.spawn() -> Result<Child, io.IoError>` with streaming pipes for long-lived subprocesses or shell-style pipelines.
  - `env.args_bytes() -> list<bytes>` for raw non-UTF-8 argument forwarding into `Command.arg(bytes | str)`.
  - `IoError.kind() -> IoErrorKind` once virtual-module/source-module enum exports are designed (`RFC-0008` §4.5 #4); `not_found()` and `would_block()` remain valid convenience predicates.
  - `env.current_dir() -> Result<str, io.IoError>` and `env.vars() -> dict<str, str>`.

## 5. Drawbacks

1. **No streaming child I/O or `cwd` in v1**: Callers needing incremental stdout streaming, interactive child stdin, or a different working directory wait for additive follow-ups (`spawn() -> Child`, `Command.cwd`). (`posix_spawn_file_actions_addchdir_np` is absent on Apple targets in `libc 0.2.189`—though present on Linux—and raises the OS floor to glibc ≥ 2.29 / macOS ≥ 10.15.)
2. **Opaque `ExitStatus` instead of pattern-matchable `enum`**: Callers inspect `st.code()`, `st.signal()`, `st.success()`, and `st.exit_code()` rather than `match st { Exited(c) => ..., Signaled(s) => ... }`.
3. **Mixed target availability inside `std.process`, `std.fs`, and `std.env`**: Users must distinguish portable items (`process.exit`, `fs.read_text`, `env.get`) from native-only items (`process.command`, `fs.create_dir_all`, `fs.canonicalize`, `env.current_exe`), although the compiler diagnoses every misuse at compile time.
4. **Native staticlib binary size**: Without `--gc-sections`, adding `posix_spawnp` + `poll` + directory-tree removal links roughly 10–25 KB of additional code into every native binary until dead-code stripping is enabled.
5. **Non-UTF-8 `typhoon run -- ARGS` pass-through gap**: Until `env.args_bytes()` exists, a self-hosted `typhoon run` reads arguments via `env.args()` (which replaces invalid UTF-8 bytes with U+FFFD), unlike the current Rust CLI's raw `OsString` pass-through.
6. **`status()` `system(3)`-style `SIGINT` loop behavior**: Because `status()` catches `SIGINT` with a no-op handler while waiting (§4.4 #2), a program that calls `status()` inside a loop will see Ctrl-C terminate only the current child while the loop continues to the next iteration unless the caller inspects `st.signal()` (e.g., `if st.signal() == 2 { break; }`) and exits.
7. **In-place aliasing on `Command` chaining**: Because `Command` configuration methods mutate `self` in place and return `self`, `let derived = base.arg("x");` mutates `base` as well (callers needing distinct variants construct separate `Command` instances).
8. **Inherited `SIGCHLD = SIG_IGN`**: If a parent spawns a Typhoon program with `SIGCHLD` ignored, `waitpid` fails with `ECHILD` (matching Rust `std::process::Command`, §4.4 #4).

## 6. Alternatives

§6.1–§6.5 correspond to the five open design questions in §7. §6.6 records smaller supporting choices.

### 6.1 v1 subprocess API scope (Question 1)

- **Option A (Recommended): Synchronous `Command` with `arg`, `args`, `stdin`, `env`, `env_clear`, `output`, `status` (no `cwd`, no `Child`).**
  - *Strengths*: Covers 100% of `B4`'s three call sites (`clang`, `brew`, `typhoon run`) plus `RFC-0010` §4.18 #5's explicit child-env promise; runtime-internal `poll(2)` makes pipe deadlocks impossible; zero open OS descriptors leak into GC objects (no `close()` or finalizers); M-small (~1.1–1.4k lines); `spawn() -> Child` and `cwd` remain purely additive.
  - *Trade-offs*: No streaming child I/O or `cwd` in v1.
- **Option A-min: Minimal 5-method `Command` (`arg`, `args`, `stdin`, `output`, `status` only — omitting `env` and `env_clear`).**
  - *Strengths*: Saves ~80 lines of `envp` construction.
  - *Trade-offs*: Fails to fulfill `RFC-0010` §4.18 #5 and forces golden tests or user scripts needing isolated child environments to shell out to `/usr/bin/env`.
- **Option B: Asynchronous / streaming `Command.spawn() -> Result<Child, io.IoError>` with pipe handles (`ChildStdin`, `ChildStdout`, `ChildStderr`, `wait`, `kill`).**
  - *Strengths*: Full generality for long-lived daemons and pipelines.
  - *Trade-offs*: Roughly doubles opaque types (~6 vs. 3) and implementation size (M–L); pushes pipe deadlock avoidance onto callers (requiring non-blocking pipe APIs or `std.net.Poller` integration); introduces `Child` PID/fd ownership and zombie leaks if callers forget `wait()` / `close()`; unused by `B4`.

### 6.2 Module placement and `ExitStatus` representation (Question 2)

- **Option M1 (Recommended): Virtual module `std.process` with 3 opaque types (`Command`, `Output`, `ExitStatus`) and `code()` / `signal()` / `success()` / `exit_code()`.**
  - *Strengths*: Respects `RFC-0012` §4.2 #3 ("No hybrid modules") and `RFC-0010` §4.1 #3 (all process APIs under `std.process`); mirrors `std.net` (`RFC-0013`); zero dependency on `RFC-0008` `enum` or virtual-table redesign.
  - *Trade-offs*: Cannot pattern-match on `ExitStatus` with `match`.
- **Option M2: Amend `RFC-0012` §4.2 #3 to allow hybrid virtual+source modules (or introduce a second module such as `std.subprocess`) so `ExitStatus` is a source `enum ExitStatus { Exited(int), Signaled(int) }`.**
  - *Strengths*: Idiomatic `match` on `ExitStatus` and public `struct Output` fields.
  - *Trade-offs*: Requires amending `RFC-0012` and designing hybrid module resolution or fragmenting `std.process` across two module names; adds a dependency on `RFC-0008` `enum` and expands both the RFC and implementation scope for minimal ergonomics gain (`B4` only needs `success()` and `exit_code()`).

### 6.3 WebAssembly semantics (Question 3)

- **Option W1 (Recommended): `Targets::NativeOnly` compile-time rejection for all new subprocess items (`typhoon_rt.wasm` +0 B, zero `loader.js` changes).**
  - *Strengths*: Consistent with `std.signal` (`RFC-0010`) and `std.net` (`RFC-0013`); catches unportable code at compile time; zero wasm binary growth or playground host surface; aligns with `docs/DESIGN.md` (wasm and playground are outside self-hosting).
  - *Trade-offs*: Programs cannot compile a single wasm binary with runtime fallback branches around `process.command`.
- **Option W2: `Targets::Both` with runtime `Err(not supported on this host)` on WebAssembly.**
  - *Strengths*: Matches `std.fs` in the browser playground (`RFC-0006`).
  - *Trade-offs*: Unlike `std.fs` (where Node.js genuinely reads/writes files), WebAssembly/WASI/playground targets here do not spawn host processes; requires adding wasm runtime stubs, host imports, `loader.js`, `wasmtime` harness, and playground plumbing purely to return errors.

### 6.4 Driver filesystem and environment primitives scope and targets (Question 4)

- **Option F1 (Recommended): Include six primitives—`fs.create_dir_all`, `fs.remove_file`, `fs.remove_dir_all`, `fs.make_temp_dir`, `fs.canonicalize`, and `env.current_exe`—in RFC-0017 as an independent PR B, all marked `Targets::NativeOnly`.**
  - *Strengths*: Fulfills `RFC-0010` §4.19 and preserves `RFC-0007` §4.4 #2 `@link` symlink deduplication in one cohesive `B1` RFC; keeps PR A and PR B decoupled and parallelizable; `typhoon_rt.wasm` +0 B and zero `loader.js` / `wasmtime` / playground changes (size S, ~400–550 lines).
  - *Trade-offs*: `std.fs` and `std.env` become mixed-target modules (existing items `Both`, 6 new items `NativeOnly`).
- **Option F2: Mark the 6 primitives `Targets::Both` and implement wasm host imports in `loader.js`, `wasmtime` harness, and playground.**
  - *Strengths*: Keeps every item in `std.fs` and `std.env` uniform across native and Node.js wasm.
  - *Trade-offs*: Requires 5–6 new wasm host imports, `typhoon_rt.wasm` growth, Node.js `loader.js` + `wasmtime` + playground changes (scaling PR B from S to M) even though no wasm consumer needs `make_temp_dir`, `canonicalize`, or `current_exe` (meaningless on wasm).
- **Option F3: Split the 6 driver primitives into a separate RFC-0018.**
  - *Strengths*: Narrower RFC-0017 title.
  - *Trade-offs*: Adds another RFC review round in `B1` for six small primitives already assigned to the subprocess RFC by `RFC-0010` §4.19.

### 6.5 Detecting "program not found" (Question 5)

- **Option E1 (Recommended): Reuse `std.io.IoError` (`run clang: not found`) + add portable inline `IoError.not_found(self) -> bool` (`Targets::Both`, mirroring `RFC-0013`'s `would_block()`).**
  - *Strengths*: Zero new error types, zero new `IoErrKind` values, zero runtime exports (+0 B `typhoon_rt.wasm`); also useful for `std.fs` callers (`remove_dir_all`, `read_text`); completely additive with future `IoError.kind()`.
  - *Trade-offs*: Adds a second boolean predicate alongside `would_block()`.
- **Option E2: Keep `IoError` unchanged and match `e.message().endswith(": not found")` in the driver.**
  - *Strengths*: Zero compiler or stdlib changes.
  - *Trade-offs*: Brittle string-matching contract in the self-hosted compiler driver.
- **Option E3: Wait for `IoError.kind() -> IoErrorKind` (`RFC-0008` §4.5 #4).**
  - *Strengths*: General error-kind enum matching.
  - *Trade-offs*: Requires first solving virtual-module enum exports (Question 2 / `RFC-0012`), coupling `std.process` to an unrelated design problem.
- **Option E4: Introduce a dedicated `std.process.ProcessError` opaque type.**
  - *Strengths*: Process-specific error methods.
  - *Trade-offs*: Prevents using `?` seamlessly between `std.fs` and `std.process` calls inside `Result<..., io.IoError>` driver functions (§3.3).

### 6.6 Supporting fixed choices

- **`Command` builder methods return `Command` (`Self`) vs. `None`**: Returning `Self` enables chained one-liners (`process.command(bin).args(rest).status()?`) while still allowing statement calls (`cmd.arg("-O2");`) under `RFC-0015` §4.9 #1 at zero allocation cost (with the aliasing trade-off noted in §5 #7: `let b = a.arg("x");` mutates `a`). Returning `None` (like `bytes`/`JsonWriter`/`std.net`) would avoid aliasing confusion but force temporary `let cmd = ...;` bindings on every simple invocation.
- **`Command.arg(value: bytes | str)` vs. `str`-only**: Reuses existing `check_bytes_or_str_arg` (`io.write`, `TcpStream.write`) with negligible complexity and avoids breaking changes when `env.args_bytes()` is added later.
- **Direct `libc::posix_spawnp` + internal `poll(2)` vs. Rust `std::process::Command`**: Keeps native staticlib binaries small (avoiding unstripped `std::process`), gives exact control over `POSIX_SPAWN_SETSIGDEF`/`SETSIGMASK` and single-thread `poll(2)` without spawning helper OS threads for stdin feeding, and matches `fs.rs`'s direct `libc` precedent.
- **`fs.make_temp_dir(prefix)` via `mkdtemp` (`0700`) vs. exposing `os.pid()` + manual `create_dir_all`**: One atomic, race-free POSIX primitive replaces `temp_dir() + pid + atomic_counter + remove_dir_all + create_dir_all` (`crates/driver/src/temp.rs:20-31`) and enforces `0700` permissions by construction.
- **`fs.remove_dir_all` via trailing-slash stripping + parent-fd `fstatat`/`openat(O_NOFOLLOW | O_DIRECTORY)`/`unlinkat` + explicit heap stack vs. path-based `lstat` + `opendir`**: Eliminates trailing-slash symlink dereference, top-level and nested TOCTOU symlink-swap races, `PATH_MAX` failures, and C-stack recursion overflows.

## 7. Unresolved questions

All five design questions and the prerequisite confirmation below were resolved on 2026-12-21 (see §8; trade-offs in §6):

1. **v1 subprocess API scope (§6.1)**: **Option A (Recommended)** synchronous `Command` with `arg`, `args`, `stdin`, `env`, `env_clear`, `output`, `status` (no `cwd`, no `Child`) vs. **Option A-min** (strictly `B4`'s 5 methods, omitting `env`/`env_clear`) vs. **Option B** (streaming `spawn() -> Child` + pipe handles)?
2. **Module placement and `ExitStatus` representation (§6.2)**: **Option M1 (Recommended)** virtual module `std.process` + 3 opaque types (`Command`, `Output`, `ExitStatus`) + `code()`/`signal()`/`success()`/`exit_code()` vs. **Option M2** (amend `RFC-0012` §4.2 #3 for hybrid modules or add a new module exporting `enum ExitStatus`)?
3. **WebAssembly semantics (§6.3)**: **Option W1 (Recommended)** `Targets::NativeOnly` compile-time rejection (`typhoon_rt.wasm` +0 B, zero `loader.js` changes) vs. **Option W2** (`Targets::Both` returning runtime `Err(not supported on this host)`)?
4. **Driver filesystem and environment primitives (§6.4)**: **Option F1 (Recommended)** include all 6 primitives (`fs.create_dir_all`, `fs.remove_file`, `fs.remove_dir_all`, `fs.make_temp_dir`, `fs.canonicalize`, `env.current_exe`) in this RFC as parallel PR B marked `Targets::NativeOnly` vs. **Option F2** (mark `Targets::Both` with 5–6 wasm host imports) vs. **Option F3** (defer to a separate RFC)?
5. **Detecting "program not found" (§6.5)**: **Option E1 (Recommended)** reuse `std.io.IoError` (`run <prog>: not found`) + portable inline `IoError.not_found() -> bool` vs. **Option E2** (message suffix comparison) vs. **Option E3** (wait for `IoError.kind()`) vs. **Option E4** (separate `ProcessError` type)?

**Prerequisite confirmation (resolved 2026-12-21)**:
- **Non-UTF-8 `typhoon run -- ARGS` pass-through (§4.2 #2)**: Rust `typhoon run` forwards raw non-UTF-8 `OsString` arguments byte-for-byte (`crates/cli/tests/cli.rs:528`). Because `std.env.args()` replaces invalid UTF-8 with U+FFFD, the self-hosted `cli` in `B4` accepts U+FFFD replacement for non-UTF-8 arguments while `Command.arg(bytes | str)` reserves the hook for a future additive `env.args_bytes() -> list<bytes>`. Confirmed acceptable for `B4`/`B5` (stage1 acceptance is gated by the native golden suite, not that Rust CLI test).

**To verify during implementation.** PR A and PR B must empirically verify and report the following items; any finding contradicting this RFC reopens the corresponding detail:

1. **Temporary `.ll` vs. `stdin` IR feeding for `B5` determinism**: On Linux CI, compile the same generated LLVM IR via (a) `clang -x ir - -x none` over `stdin` and (b) two distinct scratch `<tmp-dir>/out.ll` paths, and inspect `STT_FILE` symbols / byte-identity (`cmp`) to confirm whether temporary `.ll` files embed path-dependent symbols in ELF outputs.
2. **Linux CI glibc version**: Record the glibc version in Linux CI and build environments to confirm glibc ≥ 2.24 (guaranteeing `posix_spawnp` returns `ENOENT`/`ENOTDIR`/`EACCES` synchronously rather than spawning a child exiting `127`).
3. **Cross-OS `posix_spawnp` `PATH` and `ENOEXEC` behavior**: Verify on both Linux and macOS CI that (a) `cmd.env("PATH", ...)` and `cmd.env_clear()` do not alter program lookup (parent `PATH` is searched; child receives its own `PATH`), (b) unset-`PATH` behavior on both OSes, (c) macOS bare-name `ENOEXEC` fallback to `/bin/sh` vs. Linux `Other`, and (d) non-searchable (`000`) `PATH` directories returning `EACCES` (`PermissionDenied`) on glibc vs. `ENOENT` (`NotFound`) on macOS.
4. **Linux vs. macOS edge cases**: Confirm (a) `poll(2)` trailing-byte reads when `POLLHUP` is set, (b) `unlink(2)` on a directory normalized to `IsADirectory` on both OSes, (c) `status()` `SIGINT` handling under `SIG_DFL`, `SIG_IGN`, and `signal.catch_shutdown()`, and (d) `remove_dir_all` trailing-slash symlink safety (`"link/"`, `"link//"`) plus `openat(O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)` + `unlinkat` + `rewinddir` retry on both OSes.
5. **Zero-diff, binary size, and compile-time checks**: Report before/after sizes of `libtyphoon_runtime.a`, a native hello-world binary, and `typhoon_rt.wasm` (**+0 B**, unchanged export table and function bodies); confirm `bench/compile_time.py --check`, `deps::check_binary_deps`, `0 ignored` golden summary, and byte-identical IR/WAT snapshots for unaffected programs.

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | 2026-12-21 |
| **Status** | Accepted |
| **Outcome** | Accepted with the recommended option for all five design questions plus the non-UTF-8 argument prerequisite: (1) synchronous `Command` API with `arg`, `args`, `stdin`, `env`, `env_clear`, `output`, `status` and no `cwd`/`Child` (§6.1 Option **A**); (2) virtual module `std.process` with three opaque types (`Command`, `Output`, `ExitStatus`) and `code()`/`signal()`/`success()`/`exit_code()` (§6.2 Option **M1**); (3) `Targets::NativeOnly` compile-time rejection on WebAssembly with +0 B in `typhoon_rt.wasm` and zero `loader.js` changes (§6.3 Option **W1**); (4) six native-only driver primitives (`fs.create_dir_all`, `fs.remove_file`, `fs.remove_dir_all`, `fs.make_temp_dir`, `fs.canonicalize`, `env.current_exe`) in parallel PR B (§6.4 Option **F1**); (5) reuse `std.io.IoError` plus portable inline `IoError.not_found() -> bool` (§6.5 Option **E1**); and confirmation that self-hosted `typhoon run -- ARGS` in `B4` accepts `env.args()` U+FFFD replacement while `Command.arg(bytes \| str)` reserves the hook for future additive `env.args_bytes()`. |
| **Decision rationale** | Approved by the maintainer on 2026-12-21 with all five recommended options (`A`, `M1`, `W1`, `F1`, `E1`) and the non-UTF-8 argument prerequisite confirmation. Keeping `std.process` synchronous in the virtual module avoids hybrid-module changes, pipe deadlocks, and GC finalizers while fulfilling every `B4` native compiler driver and CLI requirement (including `RFC-0007` §4.4 #2 `@link` symlink deduplication via `fs.canonicalize`) at +0 B WebAssembly cost. The empirical checks under *To verify during implementation* in §7 remain open for PR A and PR B to report; any contradicting finding reopens the corresponding detail. |
