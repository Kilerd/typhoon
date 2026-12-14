# RFC-0006: Standard Library I/O: Arguments, Standard Input, and Files

- **RFC Number**: 0006
- **Title**: Standard Library I/O: Arguments, Standard Input, and Files
- **Status**: Accepted
- **Start Date**: 2026-12-13
- **Decision Date**: 2026-12-13
- **Depends on**: RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59)), RFC-0005 (Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60))
- **Implementation Order**: After RFC-0004 and RFC-0005, both already implemented; independent of RFC-0007 (C FFI), with which it shares only the native entry point and the golden harness (§4.14) *(Update: In the implementations, [#73](https://github.com/Kilerd/typhoon/pull/73) and [#76](https://github.com/Kilerd/typhoon/pull/76), RFC-0007 also reuses RFC-0006's lossy UTF-8 string constructor (`str_from_utf8_lossy`), stdout flush entry point (`ty_rt_flush_stdout`), and `# wasm:` directive parsing.)*
- **Tracking**: [#69](https://github.com/Kilerd/typhoon/pull/69)

## 1. Summary

This RFC gives Typhoon programs their first inputs—command-line arguments, standard input, and the contents of a file—through three small standard library modules:

1. **`std.env`, `std.io`, and `std.fs`**: `env.args()` returns the arguments after the program name; `io.read_stdin()` reads the rest of standard input and `io.read_line()` reads one line; `fs.read_text(path)` reads a whole file. They are imported with `RFC-0005`'s `import`, under the `std` namespace that RFC reserved.
2. **Errors are `Result<T, IoError>` values**: Every function that can fail returns a `Result` (`RFC-0004`), so `?` propagates it. `IoError` is an opaque built-in type with a `message()` method and `Repr`. Its text comes from a fixed table, never from the operating system, so both backends print the same bytes.
3. **Text in, valid `str` out**: Every byte read is validated as UTF-8 at one runtime entry point. Standard input or a file that is not valid UTF-8 yields an `Err`, and invalid bytes in arguments become U+FFFD, so the invariants that `len` and slicing rely on always hold.
4. **Built into the compiler and the runtime**: The `std` modules are virtual. The compiler resolves them from a table and lowers calls to new `ty_*` runtime functions, so they also work in single-file programs and in the playground. The WebAssembly runtime gains six host imports beside `host_write` and `host_exit`.
5. **Same inputs, same output**: The two-backend rule is restated in terms of a program's inputs; the golden harness gains `# arg:`, `# stdin:`, `# stdin-file:`, and `# stderr-exact:` directives; and programs that do not use the library compile to byte-identical LLVM IR and WebAssembly.

Design options are compared in §6, and the decision is recorded in §8.

## 2. Motivation

A Typhoon program cannot read any input today. The native entry point is `define i32 @main()` without `argc` or `argv`, so although `typhoon run main.ty -- a b` forwards `a b` to the binary, the program never sees them. Nothing reads standard input, and nothing opens a file. The WebAssembly runtime imports only `host_write` and `host_exit`, and none of its three hosts—the Node.js loader, the playground worker, and the `wasmtime` test harness—has any notion of input. Every example and benchmark therefore generates its own data, and the language cannot express the simplest useful tool: a filter that reads lines and prints a summary.

The groundwork exists. `RFC-0004` provides recoverable errors (`Result<T, E>`, `?`, and `fn main() -> Result<None, E>`) and anticipates an IO library returning `Result<T, IoError>`; `RFC-0005` reserves the `std` namespace for it (`import std.io`). This RFC adds the smallest library that makes input possible, and fixes the conventions—module names, the error type, UTF-8 handling, the runtime and host interfaces, and the testing rules—that later library work extends.

| Goal | Requirement on the library |
|---|---|
| Python-like readability | Reading input reads like Python: `io.read_line()` for `input()`, `io.read_stdin()` for `sys.stdin.read()`, and `fs.read_text(path)` for `Path(path).read_text()`. |
| Rust-like strong typing | Every failure appears in the signature as `Result<T, IoError>`, so it cannot be dropped silently (`RFC-0004` §4.5) and `?` propagates it. |
| Compiled, single binary | No new dynamic library: the native implementation uses the Rust standard library already linked into the runtime, and the wasm package stays four files. |
| Go-level performance | Reading an input costs one validation pass and one copy; programs that read nothing compile exactly as before. |
| Native and WebAssembly backends | The same program with the same inputs prints the same bytes on both backends, and a host that lacks a capability returns a deterministic `Err` instead of trapping. |

Two longer-term goals constrain the design without being in scope: compiling the Typhoon compiler with itself, which needs arguments, reading and writing files, and running `clang`; and writing a network service in Typhoon, which needs sockets and a runtime that can schedule blocking operations. §4.15 shows that the choices made here leave room for both.

## 3. Guide-level explanation

All examples use the accepted syntax of `RFC-0001`–`RFC-0005`; only the `std` functions and `IoError` are new. Each subsection is a separate program. Shell sessions show the command and its standard output, and say so where a line goes to standard error.

### 3.1 Command-line arguments

```typhoon
import std.env

fn main() {
    let args = env.args()
    print(len(args), args)
    for i in range(len(args)) {
        print(f"{i}: {args[i]}")
    }
}
```

```text
$ typhoon run args.ty -- alice "bob smith"
2 ["alice", "bob smith"]
0: alice
1: bob smith
```

`env.args()` holds only the arguments after the program name, so a program prints the same text however it was started: as a native binary, under Node.js, or in the playground. Each call returns a new list.

### 3.2 Reading standard input

`io.read_line()` returns the next line without its line ending, or `None` at the end of the input; `io.read_stdin()` returns everything that is left. Both return a `Result`, which `?` unwraps:

```typhoon
import std.io

fn main() -> Result<None, io.IoError> {
    let mut total = 0
    let mut count = 0
    while True {
        let line = io.read_line()?           # `line: str | None`
        if line is None {
            break
        }
        let n = int.parse(line)              # `line: str` after the `break`
        if n is Err {
            print(f"skip {repr(line)}: {n}")
            continue
        }
        total = total + n
        count = count + 1
    }
    print(f"{count} numbers, total {total}")
    return Ok(None)
}
```

```text
$ printf '10\n20\r\nabc\n\n12' | typhoon run sum.ty
skip "abc": invalid digit
skip "": empty string
3 numbers, total 42
```

A line ends at `\n`. `read_line` removes the `\n` and a `\r` just before it, so Windows line endings parse cleanly, and the last line counts even without a final newline. Before it waits for input, the runtime flushes whatever the program has printed, so a prompt such as `print("name?")` right before `io.read_line()` is visible—to a person at a terminal or to a program at the other end of a pipe—before the read blocks. Reading the whole input at once suits programs that treat it as one text. `len` counts code points, which is one reason the input must be valid UTF-8:

```typhoon
import std.io

fn main() -> Result<None, io.IoError> {
    let text = io.read_stdin()?
    let lines = text.split("\n")
    let mut words = 0
    for line in lines {
        for word in line.split(" ") {
            if word != "" { words = words + 1 }
        }
    }
    print(len(lines) - 1, words, len(text))
    return Ok(None)
}
```

```text
$ printf 'hello world\nnaïve café\n' | typhoon run wc.ty
2 4 23
$ printf 'caf\351\n' | typhoon run wc.ty
error: IoError("read stdin: invalid UTF-8")
```

The `error:` line goes to standard error, and the exit code is 1 (`RFC-0004` §4.4 #6).

### 3.3 Reading a file

```typhoon
import std.fs

@derive(Repr)
struct ConfigError {
    path: str
    msg: str
}

fn load_port(path: str) -> Result<int, ConfigError> {
    let text = fs.read_text(path)
    if text is Err {
        return Err(ConfigError(path=path, msg=text.message()))   # `text: IoError` here
    }
    let port = int.parse(text.strip())                           # `text: str` after the early return
    if port is Err {
        return Err(ConfigError(path=path, msg=port))
    }
    return Ok(port)
}

fn main() {
    print(load_port("port.txt"))
    print(load_port("missing.txt"))
    print(load_port("."))
}
```

With a file `port.txt` that contains `8080` and a newline:

```text
Ok(8080)
Err(ConfigError(path="missing.txt", msg="read missing.txt: not found"))
Err(ConfigError(path=".", msg="read .: is a directory"))
```

A relative path is resolved against the working directory. `IoError` is opaque: it has no fields, no constructor, and no `==`, and `message()` returns its text. As with every error type, `?` requires identical error types (`RFC-0004` §4.4 #1), so a function with its own error type converts explicitly, as `load_port` does. The type is written `io.IoError` after `import std.io`, or `IoError` after `import std.io.IoError`; using a value of the type needs no import at all, as `load_port` shows.

### 3.4 Errors that reach `main`

```typhoon
import std.env
import std.fs
import std.io

fn main() -> Result<None, io.IoError> {
    for path in env.args() {
        let text = fs.read_text(path)?
        print(path, len(text.split("\n")) - 1)
    }
    return Ok(None)
}
```

```text
$ typhoon run lines.ty -- notes.txt todo.txt nope.txt
notes.txt 3
todo.txt 12
error: IoError("read nope.txt: not found")
```

The first two lines are standard output; the `error:` line is standard error, and the exit code is 1.

### 3.5 Node.js and the playground

A program built with `--target wasm` reads the same inputs under Node.js as the native binary does:

```text
$ typhoon build --target wasm lines.ty
$ node lines.js notes.txt todo.txt
notes.txt 3
todo.txt 12
```

The browser playground has a standard-input box and an arguments field (§4.10). With `10`, `20`, and `12` on separate lines in the box, `sum.ty` from §3.2 prints `3 numbers, total 42` there too. The playground has no file system, so reading a file is a deterministic error rather than a crash:

```typhoon
import std.fs

fn main() {
    let r = fs.read_text("data.txt")
    if r is Err {
        print(r.message())
    }
}
```

```text
read data.txt: not supported on this host
```

Natively, or under Node.js in a directory without `data.txt`, the same program prints `read data.txt: not found`.

## 4. Reference-level design

> This section specifies the accepted design (§8). Each rule is stated once.

### 4.1 The `std` namespace and its modules

1. **`std` names the standard library**: An import path whose first segment is `std` names a standard library module or an item of one, replacing `RFC-0005` §4.2 #2's diagnostic ``the `std` module namespace is reserved``. Standard modules are *virtual*: the compiler knows them from a built-in table, reads no file for them, and never makes them nodes of the import graph, so they cannot take part in a cycle. A file `std.ty` or a directory `std/` under the root is never consulted. *(Update: Accepted `RFC-0012`, [#82](https://github.com/Kilerd/typhoon/pull/82), extends `std` to encompass two strictly disjoint tables—compiler-embedded source `std` modules in `crates/std-sources` and virtual `std` modules here; source `std` modules participate in the loader's import graph and cycle checks while still never consulting user `std.ty` or `std/` files, RFC-0012 §4.2.)*
2. **Items**: This RFC defines exactly these items. Calls take positional arguments only, like built-in methods.

| Module | Item | Signature |
|---|---|---|
| `std.env` | `args` | `fn args() -> list<str>` |
| `std.io` | `read_stdin` | `fn read_stdin() -> Result<str, IoError>` |
| `std.io` | `read_line` | `fn read_line() -> Result<str \| None, IoError>` |
| `std.io` | `IoError` | An opaque type with the method `fn message(self) -> str`, implementing `Repr` (§4.5) |
| `std.fs` | `read_text` | `fn read_text(path: str) -> Result<str, IoError>` |

   The `IoError` in `std.fs`'s signature is the type declared in `std.io`. Diagnostics call it `std.io.IoError` (`RFC-0005` §4.3 #7), while its run-time text is `IoError(...)` (§4.5 #3).
3. **Import forms**: Every `RFC-0005` form applies: `import std.io` binds `io`, `import std.io as sio` binds `sio`, and `import std.io.IoError` or `import std.fs.read_text as read` binds one item. The standard library has no submodules, so a three-segment path `std.m.x` is always an item import, and a longer path is rejected as in `RFC-0005` §4.2 #4 (methods cannot be imported); for `std` paths this replaces that rule's module-first lookup of files (§4.16). If a later RFC adds standard submodules, so that `std.io.x` could name either a module or an item, the table obeys `RFC-0005` §4.2 #5: no standard module declares an item with the same name as one of its submodules, which a unit test over the table enforces. Module-first resolution then gives every `std` path exactly one meaning, as it does for user modules. All standard items are public. `RFC-0005`'s namespace rules hold unchanged: an imported `read_text` collides with a declared `fn read_text`, `let io = 1` after `import std.io` reports that `io` already refers to a module (`RFC-0005` §4.3 #4), and a local may shadow an imported item. *(Update: Accepted `RFC-0012`, [#82](https://github.com/Kilerd/typhoon/pull/82), enforces module-first lookup and the one-meaning-per-path invariant across the union of embedded source `std` modules and virtual `std` modules, RFC-0012 §4.2 #2–#4.)*
4. **Unknown paths**: `import std` reports ``the standard library is not a module`` (help: ``import one of its modules, such as `import std.io` ``). `import std.net` reports ``cannot find module `std.net` `` with a note listing `std.env`, `std.fs`, and `std.io` *(updated by `RFC-0010` §4.1 #3 to list `std.env`, `std.fs`, `std.io`, `std.process`, `std.signal`, and `std.time`, by `RFC-0012` §4.2 #2 to list the sorted union of virtual and embedded source `std` modules plus namespace help when a path is a prefix of source `std` submodules, and by `RFC-0013` §4.1 adding `std.net` to the virtual module list)*. `import std.io.read_text` reports the existing ``module `std.io` has no item `read_text` ``, with help naming `std.fs.read_text` when another standard module declares the item.
5. **Functions are not values**: `io.read_line` without a call is reported like any other function used as a value (`RFC-0005` §4.3 #5).
6. **Target-specific items**: Each table row records which backends support it. Every item in this RFC is available on both, so nothing here uses the field. It exists so that a later module that only makes sense natively (for example, a future `std.net` if wasm hosts cannot provide sockets) can be rejected by the wasm backend and the playground at compile time. How a native-only feature is marked and diagnosed is specified by `RFC-0007`, which introduces the first one.

### 4.2 `std.env.args`

1. **Contents**: The program's arguments, in order, excluding the program name (C's `argv[0]`). Each call returns a new `list<str>`, so changing it does not affect later calls; the immutable strings themselves are shared.
2. **Sources**: A native binary receives them from the operating system (`typhoon run main.ty -- a b` already forwards `a b`); the Node.js loader uses `process.argv.slice(2)`; the playground uses its arguments field (§4.10); the golden harness uses `# arg:` directives (§4.12).
3. **Never fails**: Bytes that are not valid UTF-8 are replaced by U+FFFD, one replacement per maximal invalid subsequence (the rule of Rust's `String::from_utf8_lossy` and the WHATWG decoder). `args()` therefore returns `list<str>` rather than a `Result`.

### 4.3 Standard input: `read_stdin` and `read_line`

1. **One buffer**: The runtime owns one standard-input buffer, shared by both functions and refilled from the host in chunks of 64 KiB. Each call consumes bytes from it in order, so interleaving `read_line` and `read_stdin` never loses or repeats input: after `let header = io.read_line()?`, `io.read_stdin()?` returns exactly the bytes after the header's line ending. Bytes that the runtime has buffered are no longer visible to other readers of file descriptor 0; how code outside the runtime may share standard input is not specified here (§4.14 #3).
2. **`read_stdin()`**: Returns every remaining byte, up to the end of the input, as one `str`, or `Ok("")` when nothing remains. On an interactive terminal it blocks until the end of the input (Ctrl-D).
3. **`read_line()`**: Reads through the next `\n` and returns the bytes before it, minus one `\r` immediately before the `\n`. If the input ends after at least one byte without a `\n`, it returns those bytes; if it ends before any byte, it returns `Ok(None)`. An empty line is `Ok("")`, and a `\r` that is not followed by `\n` stays in the line.
4. **The end of the input is final**: Once the runtime has seen the end of the input, it never asks the host again: later `read_line` calls return `Ok(None)` and `read_stdin` returns `Ok("")`. A closed or absent standard input (`< /dev/null`, a golden case without input directives, the playground with an empty box) reads as empty.
5. **Invalid UTF-8**: Each piece returned is validated (§4.6). A piece that is not valid UTF-8 yields `Err` with the message `read stdin: invalid UTF-8`. Its bytes are consumed all the same—a whole line including its ending, or the whole rest of the input—so a program can skip a bad line and keep reading. Splitting at the byte `\n` never cuts a character, because `0x0A` never occurs inside a multi-byte UTF-8 sequence.
6. **Read failures**: An error reported by the operating system or host while reading yields `Err` with `read stdin: other error` (§4.5 #4), and the runtime then treats the input as ended. *(Update: The implementation, [#73](https://github.com/Kilerd/typhoon/pull/73), does not count a standard input in non-blocking mode that has no data yet (`EAGAIN`) as a read failure: the read waits for input, as #2 requires—natively with `poll`, under Node.js by retrying `fs.readSync`—so both backends behave alike, §4.11.)*
7. **Standard output while reading**: Standard output is buffered: natively in a 64 KiB buffer, and on wasm in a buffer that is drained at the end of every `print`. Before every refill of the buffer of #1—each read that the runtime issues to the host's standard input, on both backends—the runtime flushes standard output if any output is pending, whether standard input is a terminal, a pipe, or a file. A call served entirely from bytes already buffered issues no read and flushes nothing, and once the end of the input has been seen (#4) there are no more refills. A prompt printed before `read_line` is therefore always visible before the program waits, as with Python's `input()`, including to a program at the other end of a pipe that waits for the prompt before it answers. Flushing changes only *when* output appears, never its bytes; §4.13 #4 gives the cost. In general the runtime may flush standard output at any time—when the buffer fills, before each refill of standard input, before a `panic:` or `error:` message, and at exit—and programs must not rely on output appearing only at exit. *(Updated by `RFC-0010` §4.2 #6: `io.flush()` is now provided, and standard output is also flushed before every write to standard error, before every `std.fs` operation, before C FFI calls, and at `process.exit`.)*

### 4.4 `std.fs.read_text`

1. **Paths**: `path` is passed to the host as its UTF-8 bytes. A relative path is resolved against the process's working directory (natively and under Node.js; in the golden harness, the run's temporary directory, §4.12 #2), and an absolute path is used as is. There is no `~` expansion, globbing, or normalization. A path that is empty or contains a NUL byte cannot name a file, so the runtime reports `not found` without asking the host *(empty path added by `RFC-0010` §4.8 #4)*.
2. **Contents**: The whole file, validated as UTF-8 (§4.6) and returned as one `str`. Line endings are not translated, and a leading byte-order mark is kept as the character U+FEFF. Special files such as a FIFO are read until their end; reading `/dev/stdin` this way bypasses the buffer of §4.3.
3. **Errors**: As listed in §4.5 #4. The function never retries and never returns partial contents.
4. **Size**: Limited only by memory—natively by what the collector can allocate, and on wasm by the 4 GiB linear memory, which v1 never reclaims (§4.13 #4 gives the peak). Running out of memory ends the program as any other allocation failure does, and such a run is outside the two-backend comparison (§4.11).
5. **The name**: `read_text` states that the file is decoded as text. Binary files are read by `read_bytes` (`RFC-0009` §4.9), and files will be written by `write_text` and `write_bytes` (§4.15 #2), so no name in this RFC had to change when `read_bytes` arrived.

### 4.5 `IoError` and its messages

1. **Representation**: `IoError` is a new built-in reference type: a pointer to a runtime record that holds an error *kind* (a small integer) and the message `str`. `IoError | None` therefore uses the null-pointer niche like other references, and `Result<T, IoError>` is never pointer-free. In `sema` it is `Type::Opaque(OpaqueKind::IoError)`, a family that later runtime-owned types, such as file handles or sockets, can join.
2. **Surface**: `IoError` has no fields and no constructor: `io.IoError(...)` reports ``the type `std.io.IoError` has no constructor``. An `impl` block for it reports the existing ``cannot implement anything for the builtin type`` diagnostic, as for every built-in type (`RFC-0005` §4.5 #2). Its only method is `message()`, which returns the message text.
3. **Traits**: `IoError` implements `Repr` and renders as `IoError("<message>")`, with the message written as a `str` in container form (quoted and escaped). The text is the same at top level and inside containers, and `print`, f-string holes, `str(e)`, and `repr(e)` all produce it, so a `main` that returns `Err(e)` prints `error: IoError("...")`. `IoError` implements none of `Eq`, `Hash`, and `Ord`, so `e == f`, `==` between `Result<T, IoError>` values, and `IoError` as a `dict` key or `set` element are rejected with the existing trait diagnostics; programs compare `e.message()` instead.
4. **Message table**: A message reads `read <subject>: <reason>`, where `<subject>` is the path exactly as passed to `read_text`, or `stdin`, and `<reason>` is one of:

| Kind | `<reason>` | Native and the `wasmtime` harness (POSIX `errno`) | Node.js (`error.code`) | Playground |
|---|---|---|---|---|
| 1 | `not found` | `ENOENT`, `ENOTDIR` | `ENOENT`, `ENOTDIR` | — |
| 2 | `permission denied` | `EACCES`, `EPERM` | `EACCES`, `EPERM` | — |
| 3 | `is a directory` | `EISDIR`, when opening or reading | `EISDIR` | — |
| 4 | `invalid UTF-8` | — | — | — |
| 5 | `not supported on this host` | — | — | every `read_text` |
| 6 | `other error` | every other `errno` | every other `code` | — |

   Two reasons come from the runtime itself, identically on every host: `not found` for a path that contains a NUL byte (§4.4 #1), and `invalid UTF-8` for contents that fail validation (§4.6). The mapping is fixed and complete: every host maps each code in its column to the reason shown and every other code to `other error`, and no host maps a listed code elsewhere or adds a reason. The `wasmtime` harness opens and reads files through Rust's `std::fs` on the machine that runs the tests, so it receives the same codes as the native binary. The operating system's own text (`strerror`, Node.js messages) is never used, because it differs between Linux, macOS, and Node.js and would break §4.11. *(Extended by `RFC-0013` §4.5 #2: appends kinds `7..=13` — `would block`, `connection reset`, `broken pipe`, `address in use`, `connection refused`, `invalid address`, `timed out` — and verbs `listen`, `accept`, `connect`, `shutdown`, `poll`, `addr` scoped exclusively to `std.net` without changing `std.fs`/`std.io` kinds `1..=6`, and adds inline `IoError.would_block() -> bool` on both backends.)*
5. **One verb per operation**: The verb is always `read`, even when opening the file is what fails, because which step fails is not the same on every host: on Linux and macOS, opening a directory succeeds and reading it fails with `EISDIR`, while a host may also detect the directory when opening it. *(Extended by `RFC-0010` §4.11: messages have the form `<verb> <subject>: <reason>`, with verb `read` for reading operations, `write` for `write_text` and `write_bytes`, and `list` for `list_dir`.)*
6. **Evolution**: The kind is stored although nothing reads it yet. Once `enum` exists, `IoError` can gain `kind() -> IoErrorKind`, or a later RFC can make `IoError` itself a public `enum` once enums carry data and `match` exists; either way `message()` and the `Repr` text of #3 stay exactly as specified here, so existing programs and golden outputs keep their meaning. Later RFCs extend the table of #4 by appending kinds and reasons—a network library needs, for example, would-block, interrupted, connection-reset, and address-in-use errors—and existing reasons keep their text. Conditions that fall into `other error` today may move to a new, more specific reason, so programs must not depend on the text `other error`.

### 4.6 UTF-8 and the `str` invariant

1. **One constructor**: A runtime `str` caches `byte_len` and `char_len` in its header. `char_count`, `len`, and slicing assume valid UTF-8, and the runtime's internal string constructor does not validate. Every byte sequence that enters a program through this library—a piece of standard input, a file, or an argument—or from `bytes.decode` / `bytes.decode_lossy` (`RFC-0009` §4.5) therefore becomes a `str` through one runtime function. The bytes are first read into a staging buffer (or read directly from `bytes`); the function validates them and counts code points in a single pass, then copies them into a new atomic (unscanned) block, and any staging buffer is released. No IO or decoding function constructs a `str` any other way, and none publishes a `str` before its bytes have been validated.
2. **Policy**: Standard input and files are validated strictly (§4.3 #5, §4.4 #2). Arguments are first decoded with replacement (§4.2 #3) and then pass through the same function.
3. **Binary data**: Binary files are read as `bytes` via `std.fs.read_bytes` (`RFC-0009` §4.9).

### 4.7 Loader and `sema`

1. **Loader** (`crates/loader`): `valid_segments` no longer rejects `std`. A path whose first segment is `std` is classified as a new `ImportKind::Std` without consulting the `SourceProvider`, and it adds no edge to the import graph. The other segment rules of `RFC-0005` §4.2 #2 still apply.
2. **The table** (`crates/sema/src/stdlib.rs`): A static table describes each standard module and item: the module path, the item name, its kind (function or type), its signature, the backends that support it (§4.1 #6), and, for a function, a `StdFn` identifier. Adding a function later means adding a row and a runtime function.
3. **Binding**: For each standard module that an import names, `sema` registers a `ModuleId` whose namespace holds the table's items, all `pub`, with no AST and no bodies. `modules.by_path("std.io")` then finds it, and `RFC-0005`'s binding, qualification, visibility, and display-name rules apply without change. `IoError` is a built-in type rather than an item that must be loaded, so `fs.read_text` works without importing `std.io`.
4. **Single-file mode**: `check_module`, which the playground, single-file golden cases, and `compile_source` use, resolves imports whose first segment is `std` against the same table, so they need no loader. Any other import still reports ``cannot find module`` (`RFC-0005` §4.6 #2). *(Update: Accepted `RFC-0012`, [#82](https://github.com/Kilerd/typhoon/pull/82), moves all single-file compiler entry points and the playground onto `typhoon-loader::load_single_source` + `sema::check_program_single_file`, resolving both embedded source `std` modules and virtual `std` modules through the unified loader pipeline while keeping non-`std` import diagnostics unchanged, RFC-0012 §4.7 #2–#4.)*
5. **Calls**: A call to a standard function is checked against its signature and produces one new HIR expression, `ExprKind::StdCall { func: StdFn, args }`, whose type is the signature's return type. `e.message()` on an `IoError` receiver produces `StdCall { func: StdFn::IoErrorMessage, args: [e] }`. One HIR node serves the whole library, where `int.parse` has its own `ParseNumber`, so both backends lower every standard call through the same table.
6. **Existing rules apply**: A standard call used as a statement is an unused `Result` (`RFC-0004` §4.5 #2): `io.read_line()` alone is an error, and `let _ = io.read_line()` skips a line deliberately. Keyword arguments report the existing diagnostic for built-ins.

### 4.8 Runtime ABI and lowering

1. **Entry points** (`crates/runtime/src/io.rs`, one source for both targets; every argument and result is a pointer unless stated otherwise):

| Symbol | Signature | Behavior |
|---|---|---|
| `ty_rt_set_args` | `(argc: i32, argv: ptr)` | Native only: records C's `argc` and `argv` (#3). |
| `ty_env_args` | `() -> ptr` | A new `list<str>` (§4.2). |
| `ty_io_read_stdin` | `(out: ptr) -> ptr` | §4.3 #2. |
| `ty_io_read_line` | `(out: ptr) -> ptr` | §4.3 #3; writes null to `*out` for `None`. |
| `ty_fs_read_text` | `(path: ptr, out: ptr) -> ptr` | §4.4. |
| `ty_io_error_message` | `(e: ptr) -> ptr` | The message `str`. |
| `ty_print_io_error` | `(e: ptr)` | Writes the `Repr` text of §4.5 #3 to the current output, so `print` and the `repr` capture (`ty_repr_begin` / `ty_repr_end`) both work. |

2. **Fallible calls** follow `int.parse`'s convention (`RFC-0004` §4.6 #3). On success the function writes the payload—a `str` pointer, or null for `None`—to `*out` and returns null; on failure it leaves `*out` untouched and returns the `IoError` pointer. Generated code assembles the `Result` from the two. The `out` slot is an entry-block `alloca` natively and the existing 8-byte scratch cell on wasm, which `_start` now allocates when the program uses `.parse` or any fallible standard function. Unlike `.parse`, these functions allocate: the `str` with `ty_alloc_atomic`, and the `IoError` record with `ty_alloc`.
3. **Native arguments**: When the checked program contains a `StdCall` of `env.args`, the native entry point is `define i32 @main(i32 %argc, ptr %argv)` and calls `ty_rt_set_args(%argc, %argv)` right after `ty_rt_init`; otherwise it stays `define i32 @main()`. This composes with the entry glue of a `main` that returns a `Result` (`RFC-0004` §4.7 #6). The runtime converts the arguments to `str`s on the first `args()` call and keeps them for later calls. On wasm, `_start` does not change: `ty_env_args` asks the host (§4.9).
4. **Native implementation**: Standard input is read through `std::io::stdin` into the runtime's buffer, and files through `std::fs::File` into a staging buffer (§4.6 #1). The file's metadata only sets the buffer's initial capacity: reading always continues to the end of the file, so a file that grows or shrinks while it is read, or that reports size zero (a FIFO, many files under `/proc`), is still read completely. Errors map from `std::io::Error::raw_os_error` and `kind()` to the table of §4.5 #4. Nothing new is linked, because the runtime already links the Rust standard library.

### 4.9 WebAssembly host interface

1. **New imports**: The runtime module, `typhoon_rt.wasm`, imports six more functions from `env`, beside `host_write` and `host_exit` (`docs/DESIGN.md` §6.2.1 #1). User modules import nothing new; they still call only `ty_*` exports of the runtime.

| Import | Signature | Contract |
|---|---|---|
| `host_read` | `(fd: i32, ptr: i32, len: i32) -> i32` | Reads up to `len` bytes of `fd`—0 for standard input, or a descriptor from `host_open`—into memory at `ptr`. Returns the number of bytes read (`> 0`), `0` at the end, or a negative error code. |
| `host_open` | `(ptr: i32, len: i32) -> i32` | Opens the UTF-8 path at `ptr` for reading. Returns a descriptor `>= 3`, or a negative error code. |
| `host_close` | `(fd: i32)` | Releases a descriptor returned by `host_open`. |
| `host_args_count` | `() -> i32` | The number of arguments, excluding the program name. |
| `host_arg_len` | `(i: i32) -> i32` | The byte length of argument `i`. |
| `host_arg_copy` | `(i: i32, ptr: i32)` | Copies the bytes of argument `i` to memory at `ptr`. |

   The error codes are Typhoon's own, not the host's: `-1` not found, `-2` permission denied, `-3` is a directory, `-4` not supported on this host, and `-5` other error; the runtime treats any other negative value as `-5`. Each host maps its errors to these codes, and the runtime turns them into the kinds of §4.5 #4. *(Extended by `RFC-0010` §4.13: six more imports—`host_env_get`, `host_clock`, `host_write_file`, `host_list_dir`, `host_stat`, and `host_take`, for 14 in all—are added; every pointer and length is read as unsigned 32-bit with overflow-checked bounds; `host_env_get` and `host_list_dir` return `-6` when a result exceeds `2^31 - 1` bytes, which ends the program with `panic: out of memory`; and `runTyphoon` gains `env`, `writeFile`, `listDir`, `stat`, `stdoutBytes`, `stderrBytes`, and `exitReason`.)*
2. **Always imported**: One runtime module serves every program, so it imports all eight host functions whether or not a program reads input, and every host must provide them. The runtime and the loader ship together in the four-file package, so this changes no interface that users see.
3. **Hosts**:
   - **`crates/driver/assets/loader.js`**: `runTyphoon(options)` gains three options. `args` is an array of strings (default: empty). `stdin` is a `Uint8Array` or string consumed in order, or a function `(buffer) => bytesRead` for streaming (default: empty input). `readFile(path)` returns a `Uint8Array` and throws an error with a Node.js-style `code` on failure; when it is absent, every `host_open` returns `-4`. `host_open` calls `readFile` and serves the bytes through `host_read`, so the loader stays one dependency-free, synchronous file. Text that crosses between JavaScript strings and bytes keeps U+FEFF everywhere. In particular, the streaming decoder that turns program output into text for the `stdout` and `stderr` callbacks is created as `new TextDecoder("utf-8", { ignoreBOM: true })`: today's decoder uses the default, which drops a byte-order mark at the start of the stream, so a program that prints a file beginning with one would write different bytes under Node.js than natively. The decoder for `host_open` paths is created the same way, and `stdin` strings and arguments are encoded with `TextEncoder`, which keeps U+FEFF.
   - **The generated `<stem>.js`**: `run()` passes `process.argv.slice(2)`, a `stdin` function that calls `fs.readSync(0, buffer)`, and `fs.readFileSync`, which resolves relative paths against `process.cwd()`. `node main.js a b < in.txt` therefore behaves like the native binary. It writes program output with `fs.writeSync` on descriptors 1 and 2 instead of `process.stdout.write`, which Node.js may perform asynchronously for pipes: the program runs inside one synchronous call, so an asynchronous write would not happen before `fs.readSync(0, ...)` blocks, and the flush of §4.3 #7 would not reach the other end of the pipe.
   - **The playground worker** (`web/worker.js`): The message becomes `{ wasm, runtimeUrl, args, stdin }`; the worker passes `args` and the UTF-8 bytes of `stdin`, and no `readFile` (§4.10).
   - **The `wasmtime` harness** (`crates/driver/tests/common/wasm.rs`): `Host` gains the arguments, the standard-input bytes with a cursor, and a root directory (§4.12 #4).

### 4.10 The playground

1. **Imports**: The playground accepts imports whose first segment is `std` and keeps rejecting every other import with its current diagnostic. *(Update: Accepted `RFC-0012`, [#82](https://github.com/Kilerd/typhoon/pull/82), routes the playground through `typhoon-loader::load_single_source` + `MemoryProvider`, so portable embedded source `std` modules also compile and run in the playground while native-only source `std` modules and non-`std` imports are rejected, RFC-0012 §4.6–§4.7.)*
2. **Inputs**: Beside the editor, a standard-input text area and a one-line arguments field. Arguments are split at runs of whitespace, with no quoting. Both are sent to the worker with every run, as the complete input. The page cannot offer interactive input: a synchronous read inside the worker would need shared memory, and therefore cross-origin isolation headers, which a static GitHub Pages site cannot set.
3. **Files**: `fs.read_text` always returns `Err` with `not supported on this host` (§3.5).
4. **Highlighting**: No keyword is added, so `web/main.js` needs no highlighting change; the gate still includes `web/build.sh`.

### 4.11 The two-backend rule

`docs/DESIGN.md` §6.2.1 states that a program must produce byte-identical output under `wasmtime` and natively. Once programs read input, their output depends on it, so the rule becomes:

> **A program that both backends compile produces, when run with the same inputs and without reaching a resource limit on either backend, byte-identical standard output, the same exit code, and byte-identical standard error on both backends.** Its inputs are its arguments, the bytes of its standard input, and the files it reads, at the same paths relative to its working directory.

The rule compares the two backends on one machine, so both see the same file-system state and receive the same error codes for it, which §4.5 #4 maps to reasons by one fixed table; it says nothing about how a different operating system reports the same state. Standard error here means what the program and the Typhoon runtime write (`panic:` and `error:` lines); warnings that the native garbage collector library prints by itself are not program output.

Within such runs, exactly two differences are permitted:

1. **Missing host capabilities**: A host that lacks a capability, such as the playground's file system, makes the operation return a deterministic `Err` with `not supported on this host`. It never traps, blocks, or invents data. This is a difference between hosts, not between backends: under a capable host (Node.js, the test harness), the wasm backend behaves exactly as the native one.
2. **Flush timing**: When output becomes visible to a reader while the program runs, but never which bytes are written or their order. Both backends flush before every refill of standard input and at exit (§4.3 #7); between those points the wasm runtime hands output to its host at the end of every `print`, while the native runtime waits until its 64 KiB buffer fills.

*(Update: Floating-point arithmetic also obeys this rule with no exception: the native backend emits plain IEEE 754 `fadd`, `fsub`, and `fmul` without LLVM's `contract` flag so multiply-add is never fused, and non-special `float ** float` operations—as well as compile-time constant folding—all use the runtime's pure-Rust `libm::pow` (`ty_float_pow`), while `x ** 0.5` stays on IEEE 754 correctly rounded `sqrt` on both backends; see `docs/DESIGN.md` §4.3.)*

**Resource limits**: A run reaches a resource limit when it runs out of memory or stack on either backend. In v1 the wasm backend never reclaims memory and has a much smaller stack than a native thread, so such a run can stop on one backend and complete on the other; it is outside the rule. It is recognizable by how it ends: with `panic: out of memory` and exit code 101 on either backend, with a wasm trap (exit code 134 and `trap:` on standard error), or with a native termination by a signal (exit code 128 + n, as the harness reports it). One of these endings for any reason other than memory or stack is a bug, not a permitted difference. In the golden suite, `# wasm: skip <reason>` is the only way to exempt a case from the wasm comparison, and it is reserved for this boundary: its reason must begin with `memory` or `stack` (§4.12 #8), so it cannot hide a difference in input or output handling. `RFC-0007` keeps `# wasm: skip` beside its `# wasm: error` and limits it to the same resource limits, never to a native-only case.

*(Updated by `RFC-0010` §4.14: inputs also include environment variables and clock readings, outputs also include written file contents and merged stdout/stderr when both refer to one file or pipe, `RLIMIT_FSIZE` joins memory and stack as a third resource limit, and a wasm host result exceeding `2^31 - 1` bytes counts under the memory limit.)*

Which programs a backend may reject at compile time is a separate matter. The C FFI RFC (`RFC-0007`) and `std.signal` (`RFC-0010` §4.5 #6) define native-only uses, which the wasm backend rejects. The two rules compose: those RFCs decide which programs both backends compile, and this rule states what those programs must produce for given inputs.

### 4.12 Golden harness

1. **Directives** (`crates/driver/tests/golden.rs`):

| Directive | Meaning |
|---|---|
| `# arg: <value>` | One argument. |
| `# stdin: <line>` | Appends `<line>` and `\n` to standard input. |
| `# stdin-file: <name>` | Standard input is the raw bytes of the file `<name>` in the case's directory—for input that is not UTF-8, contains `\r` or other control characters, lacks a final newline, or is large. |
| `# stderr-exact: <line>` | One expected line of standard error. A case that has any must produce exactly these lines on standard error, in order, each followed by `\n`, byte for byte, on both backends, as `# expect:` does for standard output. A case uses either `# stderr-exact:` or `# stderr: <substring>`, not both. |

   - **Values**: A line holds one of these four directives when, after its line terminator (`\n` or `\r\n`) and any leading spaces or tabs are removed, it starts with `#`, optional spaces, the directive's name, and `:`, which is how every directive is recognized today. Its value is the rest of the line after exactly one space that follows the `:`, kept verbatim: leading and trailing spaces and tabs belong to the value, and the parser must not trim it. (Today's `directive()` helper trims the whole line before looking at it, so these four directives read the untrimmed line instead.) Nothing after the `:` is an empty value; any other character directly after the `:`, as in `# arg:x`, is a layout error. A `\r` right before the line's `\n` belongs to the terminator, so a value never ends in `\r`, and `# stdin:` appends `\n`, never `\r\n`, whatever the source file's line endings.
   - **Empty values and repetition**: An empty `# arg:` is an empty argument, and an empty `# stdin:` appends an empty line. `# arg:`, `# stdin:`, and `# stderr-exact:` may repeat, and their values are used in order of appearance. `# stdin-file:` may appear at most once, in a directory case only, never together with `# stdin:`, and with a non-empty value: a path relative to the case directory, without `..` components, naming an existing file. Without an input directive, standard input is empty, as today.
   - **Names**: None of the names overlaps with `# stderr:`, `# wasm: skip`, or the `# wasm: error <substring>` directive that `RFC-0007` proposes.
2. **Working directory and fixtures**: *(Updated by `RFC-0010` §4.15 #3)* Every run, native or wasm, uses its own fresh temporary working directory (removed afterwards). For a directory case, it holds a copy of every file in the case's directory (`.ty` sources included; symlinks are rejected by the layout check); for a single-file case, it is empty, so any relative path it reads is deterministically `not found`.
3. **Native runs**: `run_binary` takes the standard-input bytes and a working directory. It pipes standard input and writes it from a separate thread, so a large input cannot deadlock against the child's output.
4. **`wasmtime` runs**: The host serves the `# arg:` values, `# env:` variables, and the input bytes, and resolves `host_open`, `host_write_file`, `host_list_dir`, and `host_stat` paths against the run's temporary directory (`RFC-0010` §4.13 #8). An absolute path, or one that leaves the directory through `..`, fails the test, because a golden case must not depend on files outside its directory.
5. **Layout check** (`crates/driver/tests/golden/layout.rs`): A single-file case may import `std` modules, which need no root, and still may not import anything else. Every violation of #1 is reported as a layout problem: a value not separated from its `:` by a space; `# stdin-file:` in a single-file case, repeated, empty, leaving the case directory, naming a missing file, or together with `# stdin:`; `# stderr-exact:` together with `# stderr:`; and any of the four directives in `tests/fail`.
6. **Node.js smoke test**: Nothing in CI runs the Node.js loader today. A driver test builds programs with `--target wasm`, runs `node <stem>.js` with arguments, piped standard input, and fixture files, and compares its raw standard output and standard error bytes, and its exit code, with the native binary's. The programs cover output that begins with U+FEFF (a fixture with a byte-order mark, printed first), output in which a multi-byte character straddles the wasm runtime's 8 KiB flush boundary, and the `not found` and `is a directory` error lines. The test is skipped when `node` is not installed, unless `TYPHOON_REQUIRE_NODE=1` is set; CI sets it, so the test cannot pass by being skipped.
7. **Conditions the golden suite cannot express**: `permission denied` (git does not record unreadable files, and tests may run as root) and non-UTF-8 arguments (test sources are UTF-8) are covered by runtime unit tests and by a driver test that creates the conditions at run time.
8. **`# wasm: skip <reason>`**: The directive keeps its form, and its use is limited to the resource boundary of §4.11: the reason must begin with `memory` or `stack`, naming the limit that the wasm run would reach, and the layout check reports any other reason. No case in the corpus uses `skip` today.

### 4.13 Cost

1. **Unaffected programs compile identically**: A program that calls no standard function produces a byte-identical LLVM IR file and user wasm module—the same declarations, the same `@main` signature, and no new scratch cell—even if it imports a standard module. Existing IR and WAT snapshots do not change; only `libtyphoon_runtime.a` and `typhoon_rt.wasm` change, by the new functions. *(Update: The implementation, [#73](https://github.com/Kilerd/typhoon/pull/73), fixes a bug that predates this RFC, and the fix changes programs that call no standard function: `len` of a tuple, whose length is known at compile time, folded to that length without evaluating its argument. An argument that can have an effect is now evaluated exactly once, so `print(len((side(), 0)))` prints `side` before `2`, and such a program's LLVM IR and wasm module change. `tests/run/tuple_return.ty` is the only program in the corpus affected: it calls a function inside `len`, so its IR and wasm module change while its output stays the same.)*
2. **Single binary**: Native IO goes through the Rust standard library that the runtime already links, so there is no new dynamic library, and `bench/compile_time.py --check`, which verifies that `libgc` is linked statically, is unaffected. The wasm package stays four files. Linking does not strip unused sections today, so the IO code may be present in every native binary; the implementation PR reports the size of `libtyphoon_runtime.a`, `typhoon_rt.wasm`, and a hello-world binary before and after (§7).
3. **Build time**: Standard modules are table rows: nothing is read or parsed, and a program registers at most three modules with five items. The budgets of `bench/compile_time.py` stay as they are.
4. **Run time**: Programs that read nothing run the same code, so the Go-comparison benchmarks are unaffected. Every read is staged (§4.6 #1): an input of N bytes is read into a staging buffer, validated and counted in one pass, and copied once into the `str`. Natively, one `read_stdin` or `read_text` call therefore peaks at about 2N; the staging buffer is freed when the call returns, and the `str` is collected once it is unreachable. On wasm, the host copies into linear memory in 64 KiB chunks, and one call also peaks at about 2N of linear memory; the space of the staging buffer is reused by later runtime allocations, but v1 never reclaims the `str`, so repeated reads accumulate until a run reaches the resource limit of §4.11. Under Node.js, `readFile` additionally holds the whole file, N more bytes, in the JavaScript heap until `host_close`. `read_line` validates each line inside the standard-input buffer and copies it once into its own `str`. Before each refill of standard input, the runtime checks for pending output: one load and branch when there is none, and otherwise one write system call (§4.3 #7). Input from a file or a fast pipe refills once per 64 KiB, so a filter pays at most one extra write per 64 KiB of input; a pipe whose writer delivers one line at a time can cause a refill, and so a write, per line, which is what Go's unbuffered `fmt.Println` pays on every call. Reading directly into the `str` block would save the copy, but it is not part of this design. These figures are estimates to be measured (§7). *(Update: More precisely, each refill performs one flush check and, when output is pending, writes all buffered output to completion. Refilling once per 64 KiB and paying one write system call are common-case estimates rather than strict upper bounds, because pipe reads can return short reads and writes can require short-write or retry loops.)*

### 4.14 Relationship to `RFC-0007` (C FFI)

1. **Independent**: Neither RFC requires the other, and they can be implemented in either order. Their implementations meet in two places, the native entry point (`emit_entry_point` in `crates/codegen/src/emit.rs`) and the golden harness's directive table, and whichever lands second rebases. *(Update: In the implementations, [#73](https://github.com/Kilerd/typhoon/pull/73) and [#76](https://github.com/Kilerd/typhoon/pull/76), RFC-0007 also reuses RFC-0006's lossy UTF-8 string constructor (`str_from_utf8_lossy`), stdout flush entry point (`ty_rt_flush_stdout`), and `# wasm:` directive parsing.)*
2. **The standard library stays in the runtime**: It is not reimplemented, now or later, as Typhoon code that calls libc through the FFI. The wasm target has no libc, and a future concurrent runtime needs every blocking operation to pass through it (§4.15 #3). A later RFC may move upper layers of the library into Typhoon source that calls runtime functions (§6.7 Option F3). If the FFI distinguishes functions that the runtime provides, which exist on both backends, from C functions, which exist only natively, that work can reuse the FFI's declaration syntax. The API of §4.1 does not change either way.
3. **Buffers**: This RFC specifies the standard-input buffer (§4.3 #1) and when standard output is flushed around reads (§4.3 #7). How C code shares standard input and standard output with Typhoon code is specified by `RFC-0007`.
4. **Native-only features**: §4.1 #6 leaves room for native-only standard modules; `RFC-0007` specifies how a native-only feature is marked and rejected on wasm.

### 4.15 Self-hosting, network services, and later library work

1. **Out of scope**: Writing files, environment variables, writing to standard output without a newline or to standard error, and an explicit flush were later designed in `RFC-0010` (and `bytes` / `std.fs.read_bytes` in `RFC-0009`); subprocesses and networking remain for later RFCs. This section only checks that the design leaves room for them.
2. **Self-hosting**: A Typhoon compiler written in Typhoon needs to take arguments (`env.args`), read its sources (`fs.read_text`), write `.ll` files (a later `fs.write_text`, the pair that `read_text` leaves room for), run `clang` and exit with a status (a later `std.process`, a module name this layout leaves free beside `std.env`, `std.io`, and `std.fs`), and report failure (`fn main() -> Result<None, E>` today). Emitting wasm itself would also need `read_bytes`, `write_bytes`, and the byte-string type.
3. **Network services**: A web backend needs sockets, HTTP, concurrency, and probably JSON. Keeping all IO behind runtime `ty_*` functions lets a future scheduler turn blocking reads into scheduler waits, as Go's network poller does; calls into libc from user code would bypass it. `IoError` already carries a kind, so the error kinds of sockets extend §4.5 #4 without breaking programs. The rule that a missing host capability is a deterministic `Err` carries over to a future `std.net` on wasm hosts, unless that module is native-only (§4.1 #6).
4. **Handles**: `read_line` reads only standard input. Reading lines from a socket or an open file will need a reader handle type (for example, `io.stdin().read_line()`), added beside the free functions, which remain.
5. **Output**: This RFC takes no name for writing. The read functions are named `read_*`, so `std.io` later adds `write`, `write_err`, and `flush` beside the `eprint` built-in (`RFC-0010` §4.2) without conflict. Standard output may already be flushed at any time (§4.3 #7), so a long-running service sees its logs promptly once an explicit flush and unbuffered standard error exist.
6. **Hosts**: The custom host interface of §4.9 does not run on WASI-only runtimes. Deployed services are expected to be native binaries, which it does not affect; §6.9 records when WASI should be reconsidered.
7. **Benchmarks**: `bench/k_nucleotide` keeps generating its input in-process, as its Go counterpart does. Once a `fasta` benchmark exists, a separate variant can read the Benchmarks Game input from standard input, keeping the current one as the historical baseline; both its Go and Typhoon versions would then read the whole input before splitting it (`docs/DESIGN.md` §7.2).

### 4.16 Superseded decisions and documentation updates

Upon acceptance, these sections are updated:

- **`docs/DESIGN.md` §3.3**: `main` still takes no parameters; arguments come from `std.env.args()`.
- **`docs/DESIGN.md` §4.1 and §4.2**: An `IoError` row, an opaque reference type.
- **`docs/DESIGN.md` §4.6**: The standard library modules and their functions, beside the built-ins.
- **`docs/DESIGN.md` §6.1**: `loader` classifies `std` paths, `sema` holds the standard library table, `runtime` implements IO, and `playground` accepts `std` imports.
- **`docs/DESIGN.md` §6.2.1**: #1 lists the eight host imports; #2 describes the loader's new options; #5 and the closing paragraph state the rule of §4.11, including its resource boundary and the reserved use of `# wasm: skip`.
- **`docs/DESIGN.md` §7.1**: The directives and run environment of §4.12.
- **`docs/DESIGN.md` §8 and the README milestone table**: The roadmap lists the first standard library modules with this RFC.
- **`RFC-0005`**: §4.2 #2 (`std` names the standard library instead of being only reserved, §4.1 #1), §4.2 #4 (a path whose first segment is `std` is not resolved module-first against files: `std.m` names a standard module and `std.m.x` an item of it, from the table of §4.1 #2, while §4.2 #5's one-meaning rule binds that table if standard submodules are ever added, §4.1 #3), §4.6 #2 (`check_module` resolves `std` imports), §4.7 #2 (single-file cases may import `std`), and §4.7 #4 (the playground accepts `std` imports).
- **`RFC-0004` §4.10**: The IO library it anticipates, returning `Result<T, IoError>`, is this RFC.
- **README**: The playground and WebAssembly sections describe input.

### 4.17 Migration and verification

- **Corpus**: No existing program changes meaning. `tests/fail/module_std` is rewritten: `import std.io` becomes valid, so the case tests `import std` and `import std.net` instead.
- **New `tests/run` cases** (both backends): `env.args()` with no arguments, with spaces, with an empty argument, and with non-ASCII text; `read_line` over `\n` endings, `\r\n` endings and a lone `\r` (from `# stdin-file:`), a final line without a newline, empty lines, and empty input; `read_stdin` alone, after `read_line`, and twice in a row; standard input that is not UTF-8, from `# stdin-file:`, followed by further reads; `read_text` of a fixture, of a fixture with a byte-order mark, of a missing file, and of the case directory (`.`); `IoError` in `print`, f-strings, `repr`, and containers; and `fn main() -> Result<None, io.IoError>` returning an `Err` with exit code 1. Every case whose run writes an `error:` line asserts the whole of standard error with `# stderr-exact:` (for example, `# stderr-exact: error: IoError("read missing.txt: not found")`), which checks the final newline. Together these cases cover every reason the test hosts can produce—`not found` (including a path with a NUL byte), `is a directory`, `invalid UTF-8` from standard input and from a file, and `other error` (a file name longer than the system allows)—and paths containing `"`, `\`, a newline, and non-ASCII text, whose escaping §4.5 #3 fixes.
- **New `tests/fail` cases**: `import std`, `import std.net`, `import std.io.read_text`, a local named `io` after `import std.io`, `io.IoError(...)`, `==` on `IoError`, an unused `io.read_line()`, keyword arguments to a standard function, and an `impl` block for `IoError`.
- **Runtime unit tests**: The validator and code-point count, lossy argument decoding, line splitting across buffer refills, the final end of input, and the mapping of every host error code.
- **Loader output**: `OutputStream` in `crates/driver/assets/loader.js` decodes with `ignoreBOM: true` (§4.9 #3), so Node.js and the playground keep a leading U+FEFF of program output.
- **Flush before reading**: A driver test runs a program that prints a prompt and then calls `read_line`, natively and under Node.js, with standard input connected to a pipe whose other end writes the answer only after it has read the prompt, and a timeout; without the flush of §4.3 #7 both sides would wait forever. A runtime unit test checks that a refill flushes pending output and that a call served from the buffer does not.
- **Other tests**: The Node.js smoke test, which compares raw standard output and standard error bytes with the native binary (§4.12 #6); a `permission denied` test that creates an unreadable file at run time and is skipped when running as root; and IR and WAT snapshots of one program that uses every function, pinning the `@main(i32, ptr)` signature and the new imports.
- **Gate**: Full CI (`fmt`, `clippy`, build, native and `wasmtime` golden tests), zero diff in existing IR and WAT snapshots, `web/build.sh`, `bench/compile_time.py --check`, and the Go-comparison benchmarks with no regression.

## 5. Drawbacks

1. **Text only**: Binary files and text in other encodings cannot be read until a byte-string type exists, and a file whose name is not valid UTF-8 cannot be named, because paths are `str`.
2. **An opaque error**: Until `kind()` exists, a caller can tell errors apart only by comparing `message()` text. User code cannot construct an `IoError`, so tests cannot fake an IO failure, and fallible functions with their own error types must convert by hand (`RFC-0004` §5 #1).
3. **No program name**: `env.args()` differs from Python's `sys.argv`, Go's `os.Args`, and Rust's `std::env::args()`, which all start with the program name, so ported code shifts its indices by one.
4. **Whole inputs only**: Files are read whole and memory grows with their size; there is no streaming file reader yet, and `read_line` works only on standard input (§4.15 #4).
5. **Fixed messages**: The table of §4.5 #4 drops the operating system's detail (`errno`, `strerror`): `other error` hides, for example, a path that is too long or a process with too many open files.
6. **A custom host interface**: The wasm package cannot run on WASI-only runtimes such as the `wasmtime` command line, and the runtime module imports the IO host functions even for programs without IO, so every host must provide all eight.
7. **A limited playground**: It has no file system, and its input is fixed before the run, so interactive programs and file-reading examples cannot be shown there as they behave natively.
8. **Built in, not library code**: Each new standard function needs a compiler table row and a runtime function written in Rust, rather than Typhoon source, until §6.7 Option F3 is pursued.

## 6. Alternatives

The axes below are independent, except that §6.5b applies only under §6.5 Option E1.

### 6.1 Module layout

- **Option A1 (Recommended): `std.env`, `std.io`, and `std.fs`**. *Strengths*: The same split as Rust (`std::env`, `std::io`, `std::fs`) and close to Python (`sys`, `io`, `pathlib`); writing files, environment variables, subprocesses, and networking each have an obvious later home (`std.fs`, `std.env`, `std.process`, `std.net`), so no module ever needs to be split. *Trade-offs*: A program that reads arguments and a file needs two or three imports.
- **Option A2: One `std.os` module** (Go's `os.Args` and `os.ReadFile`). *Strengths*: One import. *Trade-offs*: Every later operating-system feature accumulates in one module, and splitting it later breaks programs.
- **Option A3: Global built-ins** (Python's `input()` and `open()`). *Strengths*: No import. *Trade-offs*: Takes global names away from user code, leaves the `std` namespace that `RFC-0005` reserved unused, and offers no place for an error type.

### 6.2 The program name

- **Option B1 (Recommended): `env.args()` excludes it**; a later `env.program()` can expose it. *Strengths*: `argv[0]` is a temporary binary path under `typhoon run`, a script path under Node.js, and whatever the playground invents, so including it would make the backends' output differ for any program that prints its arguments; indices start at the first real argument. *Trade-offs*: Differs from Python, Go, Rust, and C (§5 #3).
- **Option B2: Include it**, as `sys.argv` does. *Strengths*: Familiar. *Trade-offs*: §4.11 must list `args()[0]` as a permitted difference, and golden tests cannot print it.
- **Option B3: `fn main(args: list<str>)`**. *Strengths*: The arguments are visible in the signature, as in C and Java. *Trade-offs*: Lifts the rule that `main` takes no parameters and adds a third `main` signature that must combine with `RFC-0004`'s `-> Result<None, E>`; other functions still need a way to reach the arguments.

### 6.3 Reading standard input

- **Option C1 (Recommended): `read_stdin()` and `read_line()`**, sharing one buffer (§4.3 #1). *Strengths*: The two common shapes, everything at once and line by line, like Python's `sys.stdin.read()` and `input()`; `None` at the end of the input reuses `T | None` narrowing. *Trade-offs*: Two functions, whose shared buffer must be specified.
- **Option C2: `read_stdin()` only**, followed by `text.split("\n")`. *Strengths*: The smallest surface. *Trade-offs*: Line-by-line and interactive programs must first read everything.
- **Option C3: `io.lines() -> Result<list<str>, IoError>`**. *Strengths*: Convenient for small inputs. *Trade-offs*: Holds every line at once and cannot be used interactively.
- **6.3b Line endings**: **Option R1 (Recommended): `read_line` removes `\n` and one `\r` before it**, as Rust's `lines()` and Go's `bufio.ScanLines` do. *Strengths*: Files written on Windows parse cleanly. *Trade-offs*: A program cannot tell whether a line ended in `\r\n`; programs that must reproduce line endings exactly use `read_stdin`. **Option R2: Remove only `\n`**. *Strengths*: Nothing but the `\n` is lost. *Trade-offs*: A `\r` silently remains, and `int.parse(line)` then fails on Windows input.
- **6.3c Standard output before reading**: **Option W1 (Recommended in the draft): Flush when standard input is a terminal**. *Strengths*: Prompts appear on a terminal before input is requested, while a filter fed through a pipe line by line keeps its 64 KiB output buffer. *Trade-offs*: Behavior depends on whether the input is a terminal, and a program that prints a prompt and then reads from a pipe—driven by another program that waits for the prompt before answering—never shows it, so the two programs wait for each other. **Option W2 (Selected): Always flush before refilling the input buffer** (§4.3 #7). *Strengths*: One rule on every host and for every kind of input; a prompt is always visible before a read, as with Python's `input()` and with Go, whose `fmt.Print` writes without buffering. *Trade-offs*: One flush check per refill, which becomes a write system call whenever output is pending. A refill returns whatever the host has available—a full 64 KiB from a file, but possibly a single line from a pipe whose writer produces lines one at a time—so a filter fed that way can make up to one extra write per line. **Option W3: Never flush**. *Strengths*: The simplest. *Trade-offs*: Interactive prompts stay invisible until the buffer fills or the program exits.

### 6.4 Name of the file-reading function

- **Option D1 (Recommended): `fs.read_text(path)`**, after Python's `Path.read_text`. *Strengths*: Says that the result is decoded text, and pairs naturally with a later `read_bytes`, `write_text`, and `write_bytes`. *Trade-offs*: Less familiar to Rust users.
- **Option D2: `fs.read_to_string(path)`**, as in Rust. *Strengths*: Familiar to Rust users, and names the result type. *Trade-offs*: Longer; the Typhoon type is `str`, not `String`; and the binary counterpart would be `fs.read`, a less obvious pair.
- **Option D3: `fs.read_file(path)`**, after Go's `os.ReadFile` and Node.js's `readFileSync`. *Strengths*: Short. *Trade-offs*: Does not say whether it returns text or bytes, which matters once both exist.

### 6.5 Error type

- **Option E1 (Recommended): An opaque built-in `IoError` with `message()` and `Repr`**, carrying a kind internally (§4.5). *Strengths*: Printable and propagated by `?`; no internal structure is promised, so `kind()` can be added later, like Rust's `io::Error::kind()`, without breaking programs. *Trade-offs*: No branching on kinds until then (§5 #2), and a new type family in `sema`.
- **Option E2: `str` errors**, as `int.parse` uses. *Strengths*: No new type. *Trade-offs*: Every IO function returns `Result<T, str>`; moving to a structured error later changes every signature and breaks every caller.
- **Option E3: A `pub struct IoError` written in Typhoon**. *Strengths*: Ordinary code. *Trade-offs*: `RFC-0005` makes every field of a `pub struct` public, so its fields would become part of the API; it also requires the library to be Typhoon source (§6.7 Option F2).
- **6.5b `Repr` form**: **Option T1 (Recommended): `IoError("read x: not found")`**. *Strengths*: The type is visible in `error:` lines and in containers, and the quoted message cannot be confused with the surrounding text, matching how a `str` payload prints in `Err("...")`. *Trade-offs*: Paths with quotes or backslashes appear escaped. **Option T2: `IoError(read x: not found)`**, unquoted. *Strengths*: Shorter. *Trade-offs*: A path containing `)` or `, ` is ambiguous inside a container. **Option T3: The bare message**. *Strengths*: Reads like Go's `err.Error()`. *Trade-offs*: Inside a container it is indistinguishable from a `str`, unlike how every other type prints.

### 6.6 Input that is not UTF-8

- **Option N1 (Recommended): `Err` for standard input and files; U+FFFD for arguments**. *Strengths*: A program never silently processes corrupted text, and `args()` stays infallible, as reading arguments is in Python and Go. *Trade-offs*: Two policies, and a file with one bad byte cannot be read at all.
- **Option N2: U+FFFD everywhere**. *Strengths*: Reading never fails because of encoding. *Trade-offs*: Corrupts data silently, so output can differ from input in ways that tests may not notice.
- **Option N3: `Err` everywhere**, with `args() -> Result<list<str>, IoError>`. *Strengths*: One policy. *Trade-offs*: Every program that reads its arguments must handle an error that almost never happens.
- **Option N4: Add a byte-string type now**. *Strengths*: Binary and mis-encoded data become readable. *Trade-offs*: A new built-in type, with its own representation, printing, slicing, and methods on both backends, is an RFC of its own.

### 6.7 Implementation layer

- **Option F1 (Recommended): Virtual modules in the compiler and functions in the runtime** (§4.7, §4.8). *Strengths*: An opaque type is expressible, wasm needs no libc, and single-file programs and the playground need no loader. *Trade-offs*: Each function needs compiler and runtime work in Rust (§5 #8).
- **Option F2: The library as Typhoon source**, embedded in the compiler with `include_str!` and loaded through a provider layered over the loader, with bodies that call `ty_*` functions through FFI declarations. *Strengths*: Library code is ordinary Typhoon. *Trade-offs*: Requires the FFI and private fields first, and the playground would have to adopt the loader.
- **Option F3: F1 now, with upper layers moved to Typhoon once F2's prerequisites exist**, keeping the leaf functions in the runtime. *Strengths*: The public API of §4.1 never changes. *Trade-offs*: Two mechanisms during the transition. F3 is the expected evolution of F1 rather than a competitor to it.

### 6.8 Native access to arguments

- **Option G1 (Recommended): `@main(i32 %argc, ptr %argv)` only for programs that call `env.args()`** (§4.8 #3). *Strengths*: Works with any C runtime, including a statically linked musl, and every other program keeps byte-identical IR, as with `RFC-0004`'s entry glue. *Trade-offs*: Two shapes of entry point.
- **Option G2: The runtime calls Rust's `std::env::args_os()`**. *Strengths*: No change to code generation. *Trade-offs*: The Rust standard library receives the arguments from the C runtime's initialization on glibc and from `_NSGetArgv` on macOS, but on musl it relies on a Rust `main`, which a Typhoon binary does not have; a statically linked musl binary, a likely form for container images, would then see no arguments. This needs verification on each C runtime (§7).

### 6.9 WebAssembly host interface

- **Option H1 (Recommended): Extend the custom `env.host_*` imports** (§4.9). *Strengths*: The smallest change; the loader stays one dependency-free, synchronous file, and the test harness keeps using plain `wasmtime` functions. *Trade-offs*: Not a standard, so WASI-only runtimes cannot run the package (§5 #6).
- **Option H2: Build the runtime for `wasm32-wasip1`** and use the Rust standard library's WASI support for arguments, standard input, and files. *Strengths*: A standard interface, with environment variables and clocks available later. *Trade-offs*: Changes `docs/DESIGN.md` §6.2.1 #1; browsers need a WASI shim, ending the dependency-free loader; the stability of Node.js's `node:wasi` must be checked; the harness needs `wasmtime-wasi`; `typhoon_rt.wasm` grows; and file access follows WASI's preopened-directory rules. Worth reconsidering with the library work that adds writing files and environment variables.
- **Option H3: H1 with WASI-shaped signatures** (`iovec` arrays and WASI error numbers). *Strengths*: Eases a later move to H2. *Trade-offs*: More complex host code now, for a migration that would still change the import module.

### 6.10 Playground input

- **Option P1 (Recommended): A standard-input box and an arguments field, with file reading returning `not supported on this host`** (§4.10). *Strengths*: Every program in §3 except file reading runs in the browser, and because the input is fixed before the run, no cross-origin isolation is needed. *Trade-offs*: No interactive input, and arguments cannot contain spaces.
- **Option P2: A standard-input box only**. *Strengths*: Less interface. *Trade-offs*: Programs that read arguments always see none.
- **Option P3: Neither**: the playground accepts `std` imports, standard input is empty, file reading returns `not supported on this host`, and input-reading examples run only from the command line. *Strengths*: No interface work. *Trade-offs*: The playground cannot demonstrate the feature.
- **Option P4: P1 plus an in-memory file tree**, with extra editor tabs as files. *Strengths*: File reading also runs in the browser. *Trade-offs*: Editor and sharing work comparable to `RFC-0005`'s deferred multi-file playground (its §6.7 Option P2).

## 7. Unresolved questions

All questions below were resolved on 2026-12-13 (see §8; trade-offs in §6):

1. **Playground input (§6.10)**: P1 a standard-input box and an arguments field, with file reading returning `Err` (Recommended) vs. P2 standard input only vs. P3 neither vs. P4 P1 plus an in-memory file tree?
2. **Program name (§6.2)**: B1 `env.args()` excludes it (Recommended) vs. B2 includes it vs. B3 `fn main(args: list<str>)`?
3. **Name of the file-reading function (§6.4)**: D1 `fs.read_text` (Recommended) vs. D2 `fs.read_to_string` vs. D3 `fs.read_file`?
4. **Module layout (§6.1)**: A1 `std.env`, `std.io`, and `std.fs` (Recommended) vs. A2 one `std.os` vs. A3 global built-ins?
5. **Standard input (§6.3)**: C1 `read_stdin` and `read_line` (Recommended) vs. C2 `read_stdin` only vs. C3 `io.lines()`? **5b**: R1 remove `\n` and one `\r` (Recommended) vs. R2 remove only `\n`? **5c**: W1 flush standard output when standard input is a terminal (recommended in the draft) vs. W2 always (Selected) vs. W3 never?
6. **Error type (§6.5)**: E1 opaque `IoError` (Recommended) vs. E2 `str` vs. E3 a Typhoon `pub struct`? **6b** (applies under E1): T1 `IoError("...")` (Recommended) vs. T2 unquoted vs. T3 the bare message?
7. **Input that is not UTF-8 (§6.6)**: N1 `Err` for standard input and files, U+FFFD for arguments (Recommended) vs. N2 U+FFFD everywhere vs. N3 `Err` everywhere vs. N4 a byte-string type now?
8. **Implementation (§6.7–§6.9)**: F1 virtual modules, evolving as F3 (Recommended) vs. F2 Typhoon source? G1 `argc` / `argv` only when used (Recommended) vs. G2 `std::env::args_os()`? H1 custom host imports (Recommended) vs. H2 WASI preview 1 vs. H3 WASI-shaped custom imports?

**To verify during implementation.** The following facts have not been measured. The implementation PR reports them, and a result that contradicts this RFC reopens the corresponding question:

- The time and peak memory of reading tens of megabytes through standard input and `read_text` natively, under Node.js, and under `wasmtime` (§4.13 #4).
- The behavior of Node.js's `fs.readSync(0, ...)` on a terminal, a pipe, and a redirected file, including whether it raises `EAGAIN` and how the loader must retry; and how Node.js decodes arguments that are not UTF-8, compared with §4.2 #3.
- Whether `std::env::args_os()` sees the arguments in the statically linked runtime on glibc and on musl (§6.8 Option G2).
- The size growth of `libtyphoon_runtime.a`, `typhoon_rt.wasm`, and a native hello-world binary (§4.13 #2).
- Which reason of §4.5 #4 opening a directory and reading an unreadable file produce on Linux, macOS, and Node.js.
- The share of `bench/k_nucleotide`'s run time spent generating its input (§4.15 #7).
- The build-time cost of `wasmtime-wasi` in the test harness, only if §6.9 Option H2 is chosen.

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | 2026-12-13 |
| **Status** | Accepted |
| **Outcome** | Accepted with the recommended options for every question except 5c: (1) a standard-input box and an arguments field in the playground, with file reading returning `Err` (§6.10 Option P1); (2) `env.args()` without the program name (§6.2 Option B1); (3) `fs.read_text` (§6.4 Option D1); (4) the modules `std.env`, `std.io`, and `std.fs` (§6.1 Option A1); (5) `read_stdin` and `read_line` sharing one buffer (§6.3 Option C1), with `read_line` removing `\n` and one `\r` before it (5b, §6.3b Option R1), and standard output flushed before every refill of standard input, whatever the input is (5c, §6.3c Option W2, chosen over the draft's recommended W1); (6) an opaque built-in `IoError` with `message()` and `Repr` (§6.5 Option E1), rendered as `IoError("...")` (6b, §6.5b Option T1); (7) `Err` for standard input and files that are not UTF-8, and U+FFFD for arguments (§6.6 Option N1); (8) virtual standard modules in the compiler with functions in the runtime, evolving as F3 (§6.7 Options F1 and F3), `argc` / `argv` passed to the native entry point only when `env.args()` is used (§6.8 Option G1), and custom host imports on wasm (§6.9 Option H1). |
| **Decision rationale** | The project maintainer approved the design and the recommended options for questions 1–8, except 5c. For 5c, the maintainer chose Option W2: a program that prints a prompt and then waits for input from a pipe must not leave the prompt in its buffer while the program at the other end waits for it, and programs in Python (`input()`) and Go always show such a prompt. The cost is at most one additional write per read of standard input. *(Update: More precisely, one flush check per refill of the input buffer, writing pending output to completion when present; a single additional write per refill is a common-case estimate rather than a strict upper bound, since short reads or short writes/retries can cause more system calls.)* |
