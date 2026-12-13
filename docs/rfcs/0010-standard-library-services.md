# RFC-0010: Standard Library Services: Output, Exit Status, Environment, Time, Signals, and Files

- **RFC Number**: 0010
- **Title**: Standard Library Services: Output, Exit Status, Environment, Time, Signals, and Files
- **Status**: Draft
- **Start Date**: 2026-12-13
- **Depends on**: RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59)), RFC-0005 (Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60)), RFC-0006 (Accepted, [#69](https://github.com/Kilerd/typhoon/pull/69)), RFC-0009 (Accepted, [#74](https://github.com/Kilerd/typhoon/pull/74))
- **Related**: RFC-0007 (C Foreign Function Interface, Accepted, [#70](https://github.com/Kilerd/typhoon/pull/70)), whose native-only mechanism `std.signal` uses (§4.5 #6) and whose flush before C calls joins the flush points of §4.2 #6; RFC-0008 (Enums and Pattern Matching, Accepted, [#72](https://github.com/Kilerd/typhoon/pull/72)), whose plan for `IoErrorKind` this RFC leaves unchanged (§4.18 #3)
- **Implementation Order**: After RFC-0006 and RFC-0009 are implemented, because this RFC extends RFC-0006's standard library table, standard-input buffer, error messages, host interface, and golden harness, and passes `bytes` values (§4.1 #2). Independent of RFC-0007 and RFC-0008 at the compiler level, except that `std.signal` needs RFC-0007's native-only mechanism, which whichever of the two implementations lands first adds (§4.5 #7). Scheduled in milestone `H1` of `docs/DESIGN.md` §8
- **Tracking**: [#75](https://github.com/Kilerd/typhoon/pull/75)

## 1. Summary

This RFC adds the operating-system services that a long-running program and a command-line tool need beyond `RFC-0006`'s inputs, as built-ins and standard library items:

1. **Standard error and raw output**: A built-in `eprint(...)` prints like `print` to standard error (§7 question 1). `io.write` and `io.write_err` write a `str` or `bytes` value unchanged, without a newline, and `io.flush()` flushes standard output. Standard error is unbuffered, and standard output is flushed before every write to standard error, so the two streams interleave in program order on both backends.
2. **Exit status and process start-up**: `process.exit(code)` ends the program with a status from 0 to 255; like `panic`, it is a statement that diverges. The native runtime now ignores `SIGPIPE`, so a write to a pipe or socket whose reader has gone fails instead of killing the process; a write to standard output or standard error whose reader has gone still ends it (`prog | head` behaves as before). The runtime also reopens closed standard descriptors on `/dev/null`.
3. **Environment and time**: `env.get(name)` returns `str | None`. The new module `std.time` provides Python's `time()`, `time_ns()`, `monotonic()`, and `monotonic_ns()`.
4. **Graceful shutdown, natively**: The new module `std.signal` provides `catch_shutdown()` and `shutdown_requested()`. After the first call, a first `SIGTERM` or `SIGINT` sets a flag that the program polls, and a second one ends the process. The module is native-only: the wasm backend and the playground reject it at compile time, through `RFC-0007`'s mechanism.
5. **Files and directories**: `fs.write_text` and `fs.write_bytes` create or truncate a file; `fs.list_dir` returns the sorted names in a directory; `fs.exists`, `fs.is_file`, and `fs.is_dir` query file types (§7 question 2); and `io.read_stdin_bytes()` reads the rest of standard input as `bytes`. Errors reuse `IoError` with the new verbs `write` and `list` and no new reasons.

The two-backend rule counts environment variables and clock readings among a program's inputs, the WebAssembly runtime gains six host imports, the golden harness gains `# env:` and runs every case in a cleared environment and a temporary directory, and programs that use none of these features compile to byte-identical LLVM IR and WebAssembly. Design options are compared in §6; the questions left for review are in §7.

## 2. Motivation

`RFC-0006` lets a program read its arguments, standard input, and files, and `RFC-0009` gives it a byte buffer. A program still cannot write to standard error, choose its exit status, read an environment variable, tell the time, write a file, list a directory, or stop cleanly when asked to. `RFC-0006` §4.15 and `RFC-0009` §4.9 #5 left these to "the RFC that extends the standard library next"; this is that RFC.

The milestones after the first standard library (`docs/DESIGN.md` §8) need all of them. `H1` lists them by name, `H2` and `H3` build a web server on them, and `B4` rewrites the compiler's driver in Typhoon:

| Use (milestone) | What it does | What it needs |
|---|---|---|
| Access log (`H3`) | Writes one line per request and a line at start-up and shutdown, each visible in the container's log within one second | `eprint`, unbuffered standard error |
| Configuration (`H3`) | Reads the port and the web root at start-up | `env.get` |
| `Date` header and timeouts (`H2`, `H3`) | Formats the current time once per second, measures latencies, and closes connections idle for 30 s | `time.time_ns`, `time.monotonic_ns` |
| Graceful stop (`H3`) | After `docker stop`, finishes the requests in flight and exits with status 0 within 2 s | `signal.catch_shutdown`, `signal.shutdown_requested` |
| Client disconnects (`H2`) | Survives a write to a socket whose client has gone | `SIGPIPE` ignored, so the write reports `EPIPE` |
| Example index (`H3`) | Lists the `.ty` files of `examples/` | `fs.list_dir`, `fs.is_file` |
| Self-hosted driver (`B4`) | Writes `.ll` files and the four files of a wasm package, two of them binary; prints diagnostics to standard error and exits with status 1 or 2; reads `TYPHOON_CLANG` and the other configuration variables of today's driver; checks that tool paths exist; times its phases | `fs.write_text`, `fs.write_bytes`, `eprint`, `process.exit`, `env.get`, `fs.is_file`, `fs.is_dir`, `time.monotonic_ns` |
| Binary filters | Read binary standard input and write raw bytes | `io.read_stdin_bytes`, `io.write` |

The rest of the services these programs need—sockets and an event loop, starting subprocesses, creating directories, and compound assignment—belong to later RFCs (§4.18 #5).

| Goal | Requirement on the design |
|---|---|
| Python-like readability | Python's names: `eprint` beside `print`, `time.time()` and `time.monotonic()`, `env.get`, `fs.write_text`, `fs.list_dir` for `os.listdir`, and `process.exit` for `sys.exit`. |
| Rust-like strong typing | Operations a program must handle return `Result<T, IoError>`; queries that cannot fail return plain values; an exit code outside 0–255 panics instead of being truncated. |
| Compiled, single binary | Natively, only C library functions that the runtime already links; no new dependency, and the wasm package stays four files. |
| Go-level performance | Clock reads without allocation or, on the supported platforms, a system call; one write per log line; programs that use none of this compile exactly as before. |
| Native and WebAssembly backends | The same output for the same inputs, where the inputs now include environment variables and clock readings; missing host capabilities give deterministic results; signals, which no wasm host delivers, are rejected at compile time. |

## 3. Guide-level explanation

All examples use the accepted syntax and library of `RFC-0001`–`RFC-0009`, of which `RFC-0006`'s standard modules and `RFC-0009`'s `bytes` are accepted but not yet implemented; only the built-in `eprint` and the standard library items of §4.1 are new. Each subsection is a separate program. Shell sessions show the command and what it prints, and say which lines go to standard error.

### 3.1 Standard error, raw output, and flushing

```typhoon
import std.io

fn main() {
    print("starting")
    eprint("warning:", 3, "files skipped")
    io.write("progress:")
    for i in range(3) {
        let step = i + 1
        io.write(f" {step}/3")
    }
    io.write("\n")
    eprint(["a.txt", "b.txt"])
    io.write(b"\x00\xff\n")
}
```

```text
$ typhoon build progress.ty
$ ./progress 2>&1 | head -n 4
starting
warning: 3 files skipped
progress: 1/3 2/3 3/3
["a.txt", "b.txt"]
$ ./progress 2>/dev/null | tail -c 3 | od -An -tx1
 00 ff 0a
```

`eprint` formats its arguments exactly as `print` does and writes the line to standard error. Standard error is not buffered, and the runtime flushes standard output before every write to standard error, so when both streams go to the same place (`2>&1`, a terminal, a container's log), the lines appear in the order the program wrote them. `io.write` writes a `str` or a `bytes` value exactly as it is, without a separator or a newline; it is the first way to write bytes that are not valid UTF-8, which `print` always shows as an escaped `b"..."` literal. Standard output stays buffered: a program that wants a partial line or a progress report seen before its buffer fills calls `io.flush()`, while log lines written to standard error appear at once.

### 3.2 Exit status

```typhoon
import std.env
import std.fs
import std.process

fn main() {
    let args = env.args()
    if len(args) != 1 {
        eprint("usage: count <file>")
        process.exit(2)
    }
    let text = fs.read_text(args[0])
    if text is Err {
        eprint(f"count: {text.message()}")
        process.exit(1)
    }
    let lines = text.split("\n")          # `text: str`: the branch above never falls through
    print(len(lines) - 1, "lines")
}
```

With a file `notes.txt` of three lines:

```text
$ typhoon run count.ty -- notes.txt
3 lines
$ typhoon run count.ty; echo "status $?"
usage: count <file>
status 2
$ typhoon run count.ty -- nope.txt; echo "status $?"
count: read nope.txt: not found
status 1
```

The `usage:` and `count:` lines go to standard error. `process.exit` flushes standard output and ends the program at once. Like `panic`, it can only be a statement and never returns, so no `return` follows it, and after `if text is Err { ... }` the compiler knows that `text` is a `str`. A program may choose any status from 0 to 255; the runtime itself uses 1 when `main` returns an `Err` and 101 for a panic, which a program can tell apart by their `error:` and `panic:` lines.

### 3.3 Environment variables and time

```typhoon
import std.env
import std.time

fn fib(n: int) -> int {
    if n < 2 { return n }
    return fib(n - 1) + fib(n - 2)
}

fn main() {
    let mut n = 30
    let text = env.get("FIB_N")
    if text is not None {
        let parsed = int.parse(text)
        if parsed is Ok {
            n = parsed
        }
    }
    let start = time.monotonic_ns()
    let result = fib(n)
    let elapsed_ms = (time.monotonic_ns() - start) // 1000000
    print(f"fib({n}) = {result}")
    eprint(f"took {elapsed_ms} ms")
    print(env.get("NO_SUCH_VARIABLE"), time.time() > 1700000000.0)
}
```

```text
$ FIB_N=25 typhoon run fib_env.ty
fib(25) = 75025
took 1 ms
None True
```

The `took` line goes to standard error, and its number varies from run to run. `env.get` returns `None` for a variable that is not set and `""` for one that is set but empty. `time.time()` is the wall-clock time in seconds since 1970 as a `float`, and `time.time_ns()` the same in nanoseconds as an `int`. `time.monotonic()` and `time.monotonic_ns()` never go backwards, so they measure durations; only differences between two of their readings mean anything.

### 3.4 Writing files and listing directories

```typhoon
import std.fs
import std.io

fn main() -> Result<None, io.IoError> {
    fs.write_text("notes.txt", "first\nsecond\n")?
    fs.write_bytes("logo.bin", b"\x89PNG\r\n")?
    let text = fs.read_text("notes.txt")?
    print(len(text.split("\n")) - 1, "lines")

    for name in fs.list_dir(".")? {
        if fs.is_dir(name) {
            print(name + "/")
        } else {
            print(name)
        }
    }
    print(fs.exists("missing.txt"), fs.is_file("notes.txt"), fs.is_dir("notes.txt"))

    let r = fs.write_text("no/such/dir/x.txt", "x")
    if r is Err {
        print(r.message())
    }
    return Ok(None)
}
```

Run with `typhoon run files.ty` in a directory that holds `files.ty` and a subdirectory `data`:

```text
2 lines
data/
files.ty
logo.bin
notes.txt
False True False
write no/such/dir/x.txt: not found
```

`write_text` and `write_bytes` create the file or truncate an existing one, but never create a missing directory. `list_dir` returns names only, sorted, so the output does not depend on the order in which the file system stores them. `exists`, `is_file`, and `is_dir` answer `False` whenever they cannot tell, so they never fail.

### 3.5 Stopping cleanly

```typhoon
import std.env
import std.fs
import std.signal

fn main() {
    signal.catch_shutdown()
    let mut done = 0
    let mut lines = 0
    for path in env.args() {
        if signal.shutdown_requested() {
            eprint(f"shutdown requested; stopping after {done} files")
            break
        }
        let text = fs.read_text(path)
        if text is Ok {
            lines = lines + len(text.split("\n")) - 1
        }
        done = done + 1
    }
    print(f"{done} files, {lines} lines")
}
```

Built with `typhoon build index.ty` and started as `./index logs/*.txt`, the program reads every file and prints its summary. If it receives `SIGTERM` (as `docker stop` sends) or `SIGINT` (Ctrl-C) while it runs, it finishes the file it is reading, writes the `shutdown requested` line to standard error, prints its summary for the files done so far, and exits with status 0. A second signal ends it at once, with the status a shell reports for that signal (143 or 130), so a program that stops checking can always be stopped. Signals cannot be delivered to a WebAssembly program, so the wasm backend rejects the program:

```text
$ typhoon build --target wasm index.ty
error: `std.signal` is only available on the native target
note: the program uses native-only items at 2 more places
help: signals cannot be delivered to a WebAssembly program; build a native binary with `typhoon build index.ty`
```

### 3.6 Node.js and the playground

A wasm build behaves as the native binary under Node.js: `node count-wasm/count.js nope.txt` prints the same `count:` line and exits with status 1, and `env.get` reads Node.js's environment. The browser playground has no environment variables, so `env.get` always returns `None` there, and no file system, so `fs.write_text` and `fs.list_dir` return `Err` with `not supported on this host` while `fs.exists` returns `False`. The clocks work everywhere, though browsers make them coarser. The playground shows standard output and standard error in one pane, in the order the program wrote them.

## 4. Reference-level design

> This section specifies the **recommended** option for each question of §7. Each rule is stated once.

### 4.1 Modules and items

1. **Items**: `RFC-0006` §4.1 #2's table (with `RFC-0009` §4.9 #1's `fs.read_bytes`) gains these rows. Calls take positional arguments only, and `IoError` is `RFC-0006`'s type:

| Module | Item | Signature | Backends |
|---|---|---|---|
| `std.io` | `write` | `fn write(data: bytes \| str)` | both |
| `std.io` | `write_err` | `fn write_err(data: bytes \| str)` | both |
| `std.io` | `flush` | `fn flush()` | both |
| `std.io` | `read_stdin_bytes` | `fn read_stdin_bytes() -> Result<bytes, IoError>` | both |
| `std.env` | `get` | `fn get(name: str) -> str \| None` | both |
| `std.fs` | `write_text` | `fn write_text(path: str, text: str) -> Result<None, IoError>` | both |
| `std.fs` | `write_bytes` | `fn write_bytes(path: str, data: bytes) -> Result<None, IoError>` | both |
| `std.fs` | `list_dir` | `fn list_dir(path: str) -> Result<list<str>, IoError>` | both |
| `std.fs` | `exists`, `is_file`, `is_dir` | `fn exists(path: str) -> bool`, and likewise | both |
| `std.time` | `time`, `monotonic` | `fn time() -> float`, and likewise | both |
| `std.time` | `time_ns`, `monotonic_ns` | `fn time_ns() -> int`, and likewise | both |
| `std.process` | `exit` | `fn exit(code: int)`, a diverging statement (§4.3) | both |
| `std.signal` | `catch_shutdown` | `fn catch_shutdown()` | native |
| `std.signal` | `shutdown_requested` | `fn shutdown_requested() -> bool` | native |

   One built-in function is added beside them: `eprint` (§4.2 #2).
2. **`bytes | str` parameters**: `io.write` and `io.write_err` accept a `bytes` or a `str` value, under `RFC-0009` §4.4 #1's rule for its four methods: a `str` stands for its UTF-8 bytes, which are read in place, and any other type reports ``expected `bytes` or `str`, found `int` ``. `bytes | str` remains a parameter type that programs cannot write; this RFC adds these two parameters to the places where it exists. `fs.write_text` accepts only `str` and `fs.write_bytes` only `bytes`, mirroring `read_text` and `read_bytes`.
3. **Modules**: `std.time`, `std.process`, and `std.signal` are new; there is no `std.os` (`RFC-0006` §6.1). `std.process` holds only `exit` in this RFC, and a later RFC adds subprocesses to it. The note of `RFC-0006` §4.1 #4 for an unknown standard module lists `std.env`, `std.fs`, `std.io`, `std.process`, `std.signal`, and `std.time`.
4. **Imports and names**: `RFC-0006` §4.1 #3 applies unchanged. `import std.time` binds `time` in the importing module, so a local named `time` there reports `RFC-0005` §4.3 #4's ``the name `time` already refers to the module `std.time` ``, and `import std.time as clock` avoids it. The same holds for `process`, `signal`, and `env`.
5. **Statements and must-use**: `write_text`, `write_bytes`, `list_dir`, and `read_stdin_bytes` return a `Result`, so a call alone as a statement is an unused `Result` (`RFC-0004` §4.5 #2): `fs.write_text(p, s)?` propagates the error, and `let _ = fs.write_text(p, s)` discards it deliberately. `io.write`, `io.write_err`, `io.flush`, and `signal.catch_shutdown` return `None` and are used as statements.

### 4.2 Standard output and standard error

1. **Two streams**: Standard output is buffered as `RFC-0006` §4.3 #7 specifies: natively in a 64 KiB buffer, and on wasm in a buffer drained at the end of every call that writes to it (`print` and `io.write`). Standard error is not buffered: each call that writes to it hands its bytes to the operating system or the host at once, natively in one `write` system call unless the system accepts fewer bytes (the runtime then continues with the rest), and on wasm in one `host_write(2, ...)`.
2. **`eprint(...)`**: A built-in function that takes the arguments `print` takes and formats them exactly as `print` does (`docs/DESIGN.md` §4.6): any number of positional arguments, each of a type that `print` accepts, separated by one space and followed by a newline. Its type checking, diagnostics, and result are those of `print`, so `eprint(x=1)` reports ``the builtin `eprint` does not take keyword arguments``. The whole line, newline included, is assembled first and then written in one piece (#1); a line of at most `PIPE_BUF` bytes (512 on macOS, 4096 on Linux) is therefore never interleaved with lines that other processes write to the same pipe. While the line is assembled, a struct's `__repr__` runs as it does for `print`, and output that it prints itself goes where it would go during `print`. A panic during assembly discards the partial line.
3. **`io.write(data)` and `io.write_err(data)`**: Write the bytes of `data` unchanged, with no separator and no newline: `io.write` to standard output, through the same buffer as `print`, and `io.write_err` to standard error, like `eprint`. An empty `data` has no effect. Neither returns a `Result`: like `print`, they ignore write errors, except the closed-pipe rule of §4.4 #2.
4. **Order between the streams**: Before every write to standard error—by `eprint`, `io.write_err`, a `panic:` message, or the `error:` line of a `main` that returns `Err` (`RFC-0004` §4.4 #6)—the runtime flushes standard output if any output is pending. When nothing is pending this costs one load and branch, as `RFC-0007` §4.8 #3's flush export does. The `panic:` and `error:` paths already flush first; this rule extends their behavior to every write to standard error. Consequently, when standard output and standard error refer to the same file or pipe, the merged bytes follow program order, natively and on wasm alike (§4.14 #1).
5. **`io.flush()`**: Writes out any pending standard output; natively that is one `write` when output is pending and nothing otherwise. On wasm the runtime's buffer is already empty after every call (#1), so `flush` has nothing to do; hosts deliver output when they receive it, and the playground batches it for display (`RFC-0006` §4.11, permitted difference 2). `io.flush` does not flush the C library's buffers, which C code flushes itself (`RFC-0007` §4.8 #3).
6. **Flush points**: Natively, standard output is written out when its buffer fills; before each refill of the standard-input buffer (`RFC-0006` §4.3 #7); before each C call (`RFC-0007` §4.8 #3); before each write to standard error (#4); at `io.flush()`; at `process.exit` (§4.3 #2); and when the program ends by returning from `main`, by a panic, or by an `Err` from `main`. There is no line buffering, whether or not standard output is a terminal (§6.4). `RFC-0006` §4.3 #7's statement that the runtime may flush at any time still holds, and programs must not rely on output staying buffered.
7. **Endings that lose output**: A process killed by a signal that it does not catch loses its pending standard output, as a C program loses the contents of its `stdio` buffers. This includes the second shutdown signal (§4.5 #3) and a closed standard stream (§4.4 #2). Exits through `process.exit`, a panic, or the end of `main` never lose output.

### 4.3 `process.exit` and exit statuses

1. **A diverging statement**: `process.exit(code)` is valid only as an expression statement, like `panic` (`RFC-0004` §4.6 #2). It diverges, so no `return` is needed after it, and a branch that ends with it is ignored when narrowing joins branches (`RFC-0004` §4.3 #6), as `panic` is. Used as a value, it reports ``` `process.exit(...)` can only be used as a statement``` (label: ``` `exit` produces no value```). What makes a call diverge is the item it resolves to, not its spelling: after `import std.process.exit as quit`, `quit(3)` diverges too, while a user function named `exit` is an ordinary function.
2. **Behavior**: The argument is evaluated and checked (#3). Then the runtime flushes standard output and ends the process with status `code`: natively through the C library's `exit`, which runs `atexit` handlers and then flushes C's own `stdio` buffers after Typhoon's (`RFC-0007` §4.8 #2), and on wasm through `host_exit(code)`, as the existing `ty_rt_exit` does. Nothing else happens: no `error:` line is written, even in a `main` that returns `Result`, and no further Typhoon code runs.
3. **Range**: `code` must satisfy `0 <= code <= 255`. Any other value panics with `exit code must be in range(0, 256)`, so the program ends with status 101. Natively only the low eight bits of a status reach the parent (`exit(256)` reports 0), while wasm hosts report the full value, so truncating would make the backends differ and could turn a failure into success; `RFC-0007` §4.3 #5 and `RFC-0009` §4.1 #2 made the same choice for out-of-range numbers.
4. **Statuses**: A program's exit status now has these sources:

| Status | Cause | Standard error ends with |
|---|---|---|
| 0 | `main` returns, or returns `Ok(None)` | — |
| 1 | `main` returns `Err(e)` (`RFC-0004` §4.4 #6) | `error: <repr(e)>` |
| 101 | A panic | `panic: <msg>` |
| `code` | `process.exit(code)`, any value from 0 to 255 | whatever the program wrote |
| 128 + n | Natively, the process was killed by signal n, as a shell and the golden harness report it: 141 for a closed standard stream (§4.4 #2), 143 and 130 for a second `SIGTERM` or `SIGINT` (§4.5 #3) | — |
| 134 | On wasm, a trap, as the host reports it (`RFC-0006` §4.11) | `trap: ...` |

   A program may use 1 and 101 itself; a run is classified by its last line on standard error as well as its status, as the playground does (§4.13 #7). `RFC-0006` §4.11's resource boundary is recognized by its endings, and a status chosen with `process.exit` is never one of them, whatever its value.
5. **`typhoon run`**: Propagates the program's status as it does today.

### 4.4 Runtime start-up: `SIGPIPE`, `EPIPE`, and standard descriptors

These rules concern only the native runtime; wasm hosts have neither signals nor descriptors to inherit.

1. **`SIGPIPE` is ignored**: `ty_rt_init` sets the disposition of `SIGPIPE` to "ignore". A write to a pipe or socket whose reader has gone then fails with `EPIPE` instead of killing the process.
2. **A closed standard stream still ends the program**: When a write by the runtime to file descriptor 1 or 2 fails with `EPIPE`, the runtime restores the default disposition of `SIGPIPE` and raises it, so the process ends exactly as it does today, with status 141 as a shell reports it: `prog | head` stops `prog` as before, without a `panic:` line. This covers every write the runtime makes to those descriptors: flushes of `print` and `io.write` output, `eprint`, `io.write_err`, `panic:` and `error:` lines, and the flushes of `process.exit` and the end of `main`. This is Go's rule for its standard streams.
3. **Other writes see `EPIPE`**: A write to a FIFO through `fs.write_text` or `fs.write_bytes` reports `other error` (§4.11 #2). C code called through `RFC-0007`'s FFI now receives `-1` with `errno` set to `EPIPE` from `write` or `send` on a closed pipe or socket, instead of the process being killed, as Rust and Go programs do; a later network library relies on this.
4. **Inheritance**: An ignored signal stays ignored across `exec`, so the later RFC that starts subprocesses restores the default disposition of `SIGPIPE` in the child before it executes the new program, as Rust's `std::process::Command` does. C code that starts processes through the FFI is responsible for the same.
5. **Standard descriptors**: `ty_rt_init` checks file descriptors 0, 1, and 2 with `fcntl(F_GETFD)` and opens `/dev/null` (read-write) on each one that is closed. Otherwise a program started with `>&-` could receive descriptor 1 for the next file it opens (§4.8), and `print` would write into that file. The Rust standard library's start-up does the same for Rust programs, and Typhoon binaries do not run it, because their `main` is generated by the compiler.
6. **Unchanged**: No handler for stack overflow is installed; deep recursion still ends with a signal and stays at `RFC-0006` §4.11's resource boundary.

### 4.5 `std.signal`: shutdown requests (native only)

1. **`catch_shutdown()`**: Installs runtime handlers for `SIGTERM` and `SIGINT`, with `SA_RESTART`. From then on, the first delivery of either signal does not end the process; it sets a flag. Later calls have no effect. Before the first call, both signals keep their default action.
2. **`shutdown_requested() -> bool`**: Whether the flag is set. The flag is never cleared. A call is one atomic load, with no system call.
3. **A second signal**: When `SIGTERM` or `SIGINT` arrives while the flag is already set, the handler restores the default action of that signal and raises it again, ending the process with status 143 or 130 as a shell reports it. A program that has stopped checking the flag can therefore always be stopped by a second Ctrl-C or `kill`. Its pending standard output is lost (§4.2 #7); logs on standard error are not.
4. **The handler**: It performs only async-signal-safe operations: an atomic store; a one-byte `write` to a non-blocking pipe internal to the runtime, which the first `catch_shutdown` opens with close-on-exec; and, for a second signal, `sigaction` and `raise`. It never runs Typhoon code and never allocates. The pipe is not visible to programs. It lets a later event loop include the pipe in its `poll` set, which closes the window between checking the flag and starting to wait (§4.18 #5).
5. **Blocking calls**: Under `SA_RESTART`, a read of standard input or of a file that a signal interrupts resumes after the handler, and the runtime retries any read that still fails with `EINTR`. A program blocked in `io.read_line()` therefore sees the flag only after the read returns, when input arrives or ends. Programs that must react promptly check the flag between units of work, as §3.5 does. `poll`, which the later network library uses, returns `EINTR` when a handler runs, with or without `SA_RESTART` (§7, to verify).
6. **Native only**: Every item of `std.signal` is marked native-only in the table (`RFC-0006` §4.1 #6). Under `RFC-0007` §4.10 #1, each import of the module or of one of its items, and each call of one of its items, is a native-only use, collected over every function body as that rule specifies. The wasm backend and the playground reject a program with such a use at compile time with `RFC-0007` §4.10 #2's diagnostic: ``` `std.signal` is only available on the native target``` for an import, or ``` `signal.catch_shutdown` is only available on the native target``` for a call, with the primary label on the first use, a note counting the other uses (``the program uses native-only items at 2 more places``), and the help ``signals cannot be delivered to a WebAssembly program; build a native binary with `typhoon build main.ty` ``, or in the playground ``the playground runs WebAssembly; use the command-line compiler to handle signals``. Golden cases use `RFC-0007` §4.11 #1's `# wasm: error only available on the native target`.
7. **Who adds the mechanism**: `RFC-0007` is accepted but may not be implemented when this RFC is. The list of native-only uses, the wasm backend's rejection, the playground's check, and the `# wasm: error` directive are specified by `RFC-0007` §4.10–§4.11. Whichever implementation lands first adds them, with the kinds of use it needs, and the other adds its kinds to the same list, as `RFC-0007` §4.14 #5 arranges for the other shared pieces. If this RFC lands first, the kinds are imports and calls of native-only standard items; extern calls follow with `RFC-0007`.
8. **`typhoon run`**: A terminal sends Ctrl-C to the whole foreground process group, so today `typhoon run` would die while the program keeps running. Once it has started the program, `typhoon run` ignores `SIGINT` until the program ends, so the program alone decides what Ctrl-C does. It changes its own disposition only after starting the program, because an ignored signal would be inherited (§4.4 #4). It does not forward `SIGTERM`; a service receives `SIGTERM` directly when it runs as a built binary, as it does in a container.
9. **Not included**: Other signals, which keep their default actions; handlers written in Typhoon, which would need function values; clearing the flag; and a general `signal.catch(n)`, which would need signal constants (§6.8).

### 4.6 `std.env.get`

1. **Result**: The value of the environment variable `name`, or `None` when it is not set. A variable that is set to the empty string returns `""`. Each call returns a new `str`.
2. **Names**: Compared byte for byte, so case matters. A name that is empty or contains `=` or a NUL byte cannot name a variable, so the runtime returns `None` without asking the host.
3. **Values that are not UTF-8**: Invalid bytes are replaced with U+FFFD, one per maximal invalid subsequence, the rule `RFC-0006` §4.2 #3 applies to arguments, through `RFC-0006` §4.6 #1's single string constructor. `get` therefore never fails (§6.6).
4. **When it reads**: At each call. Typhoon code cannot change the environment; C code called through the FFI can (`setenv`), and later calls then see the change.
5. **Not included**: `set`, `remove`, and a listing of all variables (§6.6, §4.19).
6. **Sources**: Natively, the process environment. Under Node.js, `process.env`; in the playground, an empty environment, so `get` always returns `None`; in the golden harness, only the variables of `# env:` directives (§4.13 #5, §4.15 #1).

### 4.7 `std.time`

1. **`time_ns() -> int`**: The wall-clock time in nanoseconds since 1970-01-01 00:00:00 UTC, not counting leap seconds (POSIX `CLOCK_REALTIME`). It follows changes to the system clock, so it can jump forward or backward between two calls. A time before 1970 is negative. An `int` holds it until the year 2262.
2. **`time() -> float`**: The same clock in seconds: the reading in nanoseconds, rounded to the nearest `float` and then divided by 10^9 with rounding to nearest. Both backends perform this conversion in the same runtime code, so the same reading gives the same `float`. Its precision is about a quarter of a microsecond for current dates.
3. **`monotonic_ns() -> int` and `monotonic() -> float`**: Nanoseconds and seconds, converted as in #2, from an unspecified starting point. Readings never decrease during a run and do not follow changes to the system clock. Only the difference between two readings in the same run is meaningful. Whether the clock advances while the machine is suspended depends on the platform.
4. **Resolution**: Host-dependent. Natively it is that of `clock_gettime`, normally one nanosecond. Under Node.js the wall clock has millisecond resolution; browsers coarsen both clocks further, especially on pages without cross-origin isolation, such as the playground's (§4.13 #4). A program must not assume that two readings differ.
5. **Cost**: Natively, a reading calls `clock_gettime`, which on Linux and macOS normally reads the clock without a system call, and allocates nothing. On wasm, a reading is one host call.
6. **No `sleep`**: Both planned uses wait in `poll` with a timeout, which the network RFC provides, and the playground's worker cannot block synchronously without cross-origin isolation (§6.7).
7. **No calendar**: Dates and their formatting, such as an HTTP `Date` header, are left to library code written in Typhoon, computed from `time_ns()`.

### 4.8 Writing files

1. **`write_text(path, text)` and `write_bytes(path, data)`**: Write the UTF-8 bytes of `text`, or the bytes of `data`, to the file at `path`, and close it. They return `Ok(None)` or `Err(e)` with an `IoError`.
2. **Creating and truncating**: A file that does not exist is created; an existing file is truncated before it is written. The directory that would contain the file must exist; it is never created (§3.4). A new file gets the permissions `0o666` masked by the process's umask, the default of the C library, Node.js, and Rust; an existing file keeps its permissions. Symbolic links are followed, so writing through a link writes its target.
3. **Not atomic, not durable**: When writing fails partway—for example because the disk is full—the call returns `Err`, and the file may hold part of the data or nothing. Another process may observe the file while it is incomplete. `Ok` means that the operating system has accepted every byte, not that the bytes are on disk; nothing calls `fsync`. Atomic replacement and appending are not part of this RFC (§6.10, §4.19).
4. **Paths**: As `RFC-0006` §4.4 #1 specifies: the UTF-8 bytes of `path`, relative to the working directory, without expansion. A path that contains a NUL byte gives `not found` without asking the host, on every host, the playground included, as `RFC-0009` §4.9 #3 orders the checks.
5. **Errors**: Messages use the verb `write` (§4.11), with `RFC-0006` §4.5 #4's reasons: `not found` when the directory does not exist or a path component is not a directory (`ENOENT`, `ENOTDIR`); `permission denied` (`EACCES`, `EPERM`); `is a directory` when `path` names a directory (`EISDIR`); `not supported on this host` in the playground; and `other error` for everything else, including a full disk, a read-only file system, an exceeded quota, and a closed pipe (§4.4 #3). Errors from opening, writing, and closing the file are all reported, and the verb does not say which step failed.
6. **Native implementation**: The file is opened with `O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC` and mode `0o666`. The runtime writes directly from the `str` or `bytes` data without copying it, continues after partial writes, retries `EINTR`, and then closes the file.

### 4.9 Listing directories and querying file types

1. **`list_dir(path)`**: The names of the entries of the directory `path`: every entry, including names that begin with `.`, except `.` and `..`. Names carry no path prefix; a symbolic link is listed under its own name and not followed. The names are sorted in ascending order of code points, which is the byte order of their UTF-8 encodings and the order in which `sorted` arranges a `list<str>`, so the result does not depend on the order in which the file system or the host returns entries. Each call returns a new list. Entries created or removed while the call runs may or may not appear.
2. **Names that are not UTF-8**: If any name is not valid UTF-8, the whole call returns `Err` with the reason `invalid UTF-8` (§6.11). Skipping such a name would hide a file, and replacing its bytes would produce a name that cannot be opened.
3. **Errors**: Messages use the verb `list` (§4.11): `not found` (`ENOENT`, and `ENOTDIR`, including when `path` names a file; `RFC-0006` §4.5 #4 maps `ENOTDIR` to `not found`, and existing mappings do not change, §5 #7), `permission denied`, `not supported on this host` in the playground, `other error`, and `invalid UTF-8` from the runtime. A path containing a NUL byte gives `not found` without asking the host.
4. **`exists(path)`, `is_file(path)`, and `is_dir(path)`**: `True` when `path` names an existing entry, a regular file, or a directory, respectively, following symbolic links, so a link whose target is missing does not exist. Any error—a missing entry, a directory on the way that cannot be searched, a NUL byte, a host without a file system—gives `False`; the functions never fail. A FIFO, socket, or device exists but is neither a file nor a directory.
5. **Checks become outdated**: The answer describes the file system at the moment of the call. A program that is about to read a file reads it and handles the `Err`, rather than checking first.
6. **Other metadata**: Sizes, times, and permissions are not part of this RFC (§7 question 2).

### 4.10 `io.read_stdin_bytes`

1. **Result**: Every remaining byte of standard input as one `bytes` value, unvalidated, or `Ok(b"")` when nothing remains.
2. **One buffer**: It consumes `RFC-0006` §4.3 #1's standard-input buffer, which `read_line` and `read_stdin` share: first the bytes already buffered, then refills until the end of the input. After `io.read_line()?`, it returns exactly the bytes after that line's ending. Once the end of the input has been seen, it returns `Ok(b"")`, and `read_line` returns `Ok(None)` (`RFC-0006` §4.3 #4).
3. **Rules it shares**: Standard output is flushed before each refill (`RFC-0006` §4.3 #7). A read failure gives `Err` with `read stdin: other error` and ends the input (`RFC-0006` §4.3 #6). `invalid UTF-8` never occurs.
4. **Cost**: As `read_stdin`: the bytes are staged and copied once into the data block of the result, a peak of about 2N for N bytes (`RFC-0006` §4.13 #4).

### 4.11 `IoError` messages

1. **Verbs**: `RFC-0006` §4.5 #4's message `read <subject>: <reason>` becomes `<verb> <subject>: <reason>`, where the verb names the operation: `read` for `read_text`, `read_bytes`, `read_stdin`, `read_line`, and `read_stdin_bytes`; `write` for `write_text` and `write_bytes`; and `list` for `list_dir`. `RFC-0006` §4.5 #5's rule—the verb names the operation, never the step that failed—applies to each verb. Every existing message keeps its text.
2. **No new reasons**: The kinds 1–6 of `RFC-0006` §4.5 #4 and their mappings are unchanged, and this RFC appends none. Conditions that only writing meets—no space, a read-only file system, an exceeded quota, a file too large, a closed pipe—are `other error` until a later RFC appends reasons for them, as `RFC-0006` §4.5 #6 allows. The runtime now also produces `invalid UTF-8` for directory entries (§4.9 #2).
3. **Unchanged surface**: `message()` and the `Repr` text keep their form: `IoError("write out.txt: permission denied")`.

### 4.12 Checking, lowering, and the runtime ABI

1. **`sema`**: Each new item is a table row (`RFC-0006` §4.7 #2), and each call produces `ExprKind::StdCall` (`RFC-0006` §4.7 #5), except `process.exit` as a statement, which produces a new diverging statement, as `panic(...)` produces `Stmt::Panic`. `eprint(...)` is checked as `print` is and produces the same HIR node with standard error as its destination. The `bytes | str` check of §4.1 #2 is `RFC-0009`'s. Exact HIR names are left to the implementation.
2. **Runtime entry points** (`crates/runtime`; lengths are `i64`, and every other argument and result is a pointer unless stated otherwise):

| Symbol | Signature | Behavior |
|---|---|---|
| `ty_eprint_begin` | `()` | Starts assembling an `eprint` line (§4.2 #2). |
| `ty_eprint_end` | `()` | Appends the newline, flushes standard output if output is pending, and writes the line to standard error. |
| `ty_io_write` | `(data: ptr, n: i64)` | §4.2 #3, to standard output. |
| `ty_io_write_err` | `(data: ptr, n: i64)` | §4.2 #3–#4, to standard error. |
| `ty_rt_flush_stdout` | `()` | `RFC-0007` §4.8 #3's export; `io.flush()` lowers to it. Whichever of the two implementations lands first adds it. |
| `ty_io_read_stdin_bytes` | `(out: ptr) -> ptr` | §4.10. |
| `ty_process_exit` | `(code: i64)` | §4.3 #2–#3; does not return. |
| `ty_env_get` | `(name: ptr) -> ptr` | §4.6; null for `None`. |
| `ty_time_ns` | `(clock: i32) -> i64` | Clock 0 is the wall clock, 1 the monotonic clock (§4.7). |
| `ty_time_secs` | `(clock: i32) -> f64` | The same reading in seconds (§4.7 #2). |
| `ty_fs_write` | `(path: ptr, data: ptr, n: i64) -> ptr` | §4.8; null on success, otherwise the `IoError`. |
| `ty_fs_list_dir` | `(path: ptr, out: ptr) -> ptr` | §4.9 #1–#3. |
| `ty_fs_kind` | `(path: ptr) -> i32` | 0 for none or any error, 1 for a regular file, 2 for a directory, 3 for anything else; `exists`, `is_file`, and `is_dir` compare the result inline. |
| `ty_signal_catch_shutdown` | `()` | Native only; §4.5 #1. |
| `ty_signal_shutdown_requested` | `() -> i8` | Native only; §4.5 #2. |

   Fallible calls follow `RFC-0006` §4.8 #2: the payload goes to `*out`, and the result is null or the `IoError`. `ty_fs_write` has no payload and therefore no `out` slot. A `bytes | str` argument is passed as a data pointer and a length (`RFC-0009` §4.4 #3), and `write_text` and `write_bytes` share `ty_fs_write` in the same way.
3. **Lowering of `eprint`**: `ty_eprint_begin()`, then exactly the `ty_print_*` calls that `print` emits for the same arguments and separators, then `ty_eprint_end()`. Between the two, the runtime directs printing into a buffer, as `repr` does with `ty_repr_begin` and `ty_repr_end`, including the suspension of the buffer while a `__repr__` runs (`docs/DESIGN.md` §3.11).
4. **Lowering of `process.exit`**: A call of `ty_process_exit`, followed by `unreachable`, as after `ty_panic`.

### 4.13 WebAssembly host interface

1. **New imports**: The runtime module, `typhoon_rt.wasm`, imports six more functions from `env`, for 14 in all. As `RFC-0006` §4.9 #2 requires, it imports every one of them whether or not a program uses it, and every host provides them; user modules import nothing new.

| Import | Signature | Contract |
|---|---|---|
| `host_env_get` | `(ptr: i32, len: i32) -> i32` | Looks up the variable whose name is the UTF-8 bytes at `ptr`. Returns the byte length of its value and holds the value as the pending result (#2), or `-1` when the variable is not set; the runtime treats any negative result as not set. |
| `host_clock` | `(clock: i32) -> i64` | The reading of clock 0 (wall clock, nanoseconds since 1970) or clock 1 (monotonic, nanoseconds). |
| `host_write_file` | `(path_ptr: i32, path_len: i32, data_ptr: i32, data_len: i32) -> i32` | Creates or truncates the file, writes the data, and closes it (§4.8). Returns `0` or a negative error code. |
| `host_list_dir` | `(ptr: i32, len: i32) -> i32` | Reads the directory and holds its entry names, each followed by a NUL byte and in any order, as the pending result. Returns the result's byte length, or a negative error code. |
| `host_stat` | `(ptr: i32, len: i32) -> i32` | Following symbolic links: `1` for a regular file, `2` for a directory, `3` for anything else, or a negative error code. |
| `host_take` | `(ptr: i32)` | Copies the pending result to memory at `ptr` and discards it. |

   The error codes are `RFC-0006` §4.9 #1's: `-1` not found, `-2` permission denied, `-3` is a directory, `-4` not supported on this host, and `-5` other error, with any other negative value treated as `-5`. `host_clock` returns an `i64`, which JavaScript receives and returns as a `BigInt`.
2. **Pending results**: A call that returns a length of zero or more leaves its result with the host. The runtime allocates that many bytes and immediately calls `host_take`, so at most one result is pending at any time. Names and values that are not UTF-8 reach the runtime unchanged, and the runtime applies §4.6 #3 and §4.9 #2.
3. **Output**: Standard output and standard error keep using `host_write` (fd 1 and 2).
4. **Behavior on each host**:

| Function | Node.js (the generated `<stem>.js`) | `wasmtime` harness | Playground |
|---|---|---|---|
| `eprint`, `io.write`, `io.write_err`, `io.flush` | Raw bytes to descriptors 1 and 2 (#6) | Captured as bytes | Shown in one pane, in order; bytes that are not UTF-8 are shown as U+FFFD |
| `process.exit` | The process's exit status | The recorded status | Shown with the status (#7) |
| `io.read_stdin_bytes` | Standard input | `# stdin:` and `# stdin-file:` bytes | The standard-input box |
| `env.get` | `process.env` | `# env:` variables only | Always `None` |
| `time.*` | `Date.now()` for the wall clock, `process.hrtime.bigint()` for the monotonic clock | The harness machine's clocks | `Date.now()` and `performance.now()`, coarsened |
| `fs.write_text`, `fs.write_bytes`, `fs.list_dir` | `node:fs` | `std::fs`, inside the run directory (#8) | `Err`: `not supported on this host` |
| `fs.exists`, `fs.is_file`, `fs.is_dir` | `node:fs` | `std::fs`, inside the run directory (#8) | `False` |
| `std.signal` | Rejected at compile time (§4.5 #6) | Rejected at compile time | Rejected at compile time |

5. **The loader** (`crates/driver/assets/loader.js`): `runTyphoon(options)` gains:
   - `env`: an object mapping names to string values (default: empty).
   - `writeFile(path, bytes)`, `listDir(path)`, which returns an array of `Uint8Array` names, and `stat(path)`, which returns `"file"`, `"dir"`, or `"other"`. Each throws an error with a Node.js-style `code` on failure, mapped as `readFile`'s errors are (`RFC-0006` §4.9 #3). When an option is absent, the corresponding import returns `-4`.
   - `stdoutBytes(bytes)` and `stderrBytes(bytes)`: callbacks that receive raw output bytes. When one is given, it replaces the text callback `stdout` or `stderr` for that stream.
6. **The generated `<stem>.js`**: Passes `process.env`, `fs.writeFileSync`, `(p) => fs.readdirSync(p, { encoding: "buffer" })`, which yields names that are not UTF-8 unchanged, and a `stat` built on `fs.statSync`. It writes output through `stdoutBytes` and `stderrBytes` with `fs.writeSync`. Today the loader decodes output into text and the `<stem>.js` encodes it again, which would turn the byte `0xFF` from `io.write` into the three bytes of U+FFFD and break the two-backend rule. When a write to descriptor 1 or 2 fails with `EPIPE`, it ends the program with status 141, which a shell reports for the native binary (§4.4 #2).
7. **The playground** (`web/worker.js`): Keeps the text callbacks and passes no file-system options, so it behaves as the table of #4 states. It labels a run `panic` only when its status is 101 and the last line on standard error begins with `panic: `, and `error` only when its status is 1 and that line begins with `error: `; any other run shows its status alone. Today it labels every status 101 and 1, which a program can now choose with `process.exit`. `eprint` joins `TYPHOON_BUILTINS` in `web/main.js`.
8. **The `wasmtime` harness** (`crates/driver/tests/common/wasm.rs`): `Host` gains the `# env:` variables, the machine's clocks, and file writing, directory listing, and `stat` resolved against the run's temporary directory (§4.15 #3). An absolute path, or one that leaves the directory through `..`, fails the test, as it does for reading (`RFC-0006` §4.12 #4).
9. **Still not WASI**: `RFC-0006` §6.9 asked to reconsider WASI preview 1 when writing files and environment variables arrive. §6.12 does so and keeps the custom imports.

### 4.14 The two-backend rule

1. **Inputs and outputs**: `RFC-0006` §4.11's rule becomes:

   > **A program that both backends compile produces, when run with the same inputs and without reaching a resource limit on either backend, byte-identical standard output, the same exit code, byte-identical standard error, and byte-identical contents of the files it writes, on both backends; when standard output and standard error refer to the same file or pipe, the merged bytes are identical too.** Its inputs are its arguments, the bytes of its standard input, the state of the file system that it observes through `std.fs` at the same paths relative to its working directory, the values of the environment variables it reads, and the clock readings it receives.

2. **Clocks**: Two runs never receive the same clock readings, so a program that prints a time stamp cannot be compared byte for byte; the rule still requires the same output for the same readings. Golden cases therefore assert relations between readings instead of values (§4.15 #5), and no test hook replaces the clocks (§6.7).
3. **Environment**: Natively and under Node.js, the program reads the process environment; the harness gives both backends the same `# env:` variables. The playground's empty environment is a different input, not a difference between backends.
4. **Signals and closed pipes**: Programs that use `std.signal` are native-only, and `RFC-0007` §4.10 #6 excludes them from the comparison. A closed standard stream is a condition of the environment; both backends then end with status 141 (§4.4 #2, §4.13 #6), and the harness, which captures output in memory, never produces it.
5. **Permitted differences**: Exactly the two of `RFC-0006` §4.11. The first, missing host capabilities, now also covers `write_text`, `write_bytes`, and `list_dir`, which return `not supported on this host` in the playground, and `exists`, `is_file`, and `is_dir`, which return `False` there. The second, flush timing, covers the native flush points of §4.2 #6: they decide when output becomes visible, never which bytes are written or in what order, including the merged order of the two streams.

### 4.15 Golden harness

1. **`# env: NAME=value`**: Sets one environment variable for the run. The text after the `:` follows `RFC-0006` §4.12 #1's rules for values: one space after the `:`, and the rest of the line kept verbatim. `NAME` is the text before the first `=`; the value may be empty and may contain `=`. The directive may repeat, but each `NAME` at most once. The layout check reports a missing `=`, an empty `NAME`, a repeated `NAME`, and the directive in `tests/fail`.
2. **A cleared environment**: Native runs start the binary with an empty environment plus the `# env:` variables, and the `wasmtime` host provides exactly those variables. No case can depend on the environment of the machine that runs the tests.
3. **A temporary working directory**: Every run, native or wasm, uses its own new temporary directory, which is removed afterwards. For a directory case, it holds a copy of every file in the case's directory, `.ty` sources included; for a single-file case, it is empty, as `RFC-0006` §4.12 #2 requires. Build outputs are never placed in it. Files that a case writes therefore never reach the checkout, and the two backends never see each other's files. `# stdin-file:` still names a file in the case's directory.
4. **Written files**: A case checks what it wrote by reading it back and printing it; there is no directive for expected files.
5. **Time**: Cases assert relations only: `time_ns()` after a fixed date in the past, `monotonic_ns()` never decreasing over a loop, and `time()` within one second of `time_ns()` converted to seconds.
6. **Signals**: `tests/run` cases that use `std.signal` carry `# wasm: error only available on the native target` and run natively without receiving a signal. Delivery is tested by driver tests (§4.20 #2).
7. **Milestones**: As `RFC-0008` §4.11 and `RFC-0009` §4.15 require, an implementation PR tags every case it adds with the milestone that `CURRENT_MILESTONE` in `crates/driver/tests/golden.rs` names when the PR lands, or raises `CURRENT_MILESTONE` in the same PR to the milestone its cases carry, so that no case is reported as ignored. Tagging the cases `H1`, this RFC's roadmap milestone, would skip all of them, because CI does not set the `TYPHOON_MILESTONE` override.

### 4.16 New names, existing programs, and migration diagnostics

1. **`eprint`**: A new built-in function. In value position a name resolves to a local, then to the module namespace, then to a built-in (`RFC-0005` §4.3 #3), so any item named `eprint` in a module's namespace hides the built-in there. A declared or imported function is called instead; a constant makes `eprint(...)` report the existing ``cannot call a value of type `int` ``, labeled ``` `eprint` is a constant```; and a module alias reports the existing ``module `eprint` is not a value``. Neither falls back to the built-in, as for `RFC-0009` §4.6 #4's `ord` and `chr`. A program that called `eprint` without declaring it did not compile before, so no valid program changes meaning.
2. **New items and modules**: Each new item previously reported ``module `std.io` has no item `write` `` (or the same for its module), and each new module ``cannot find module `std.time` ``. Standard paths never consult files (`RFC-0006` §4.1 #1), so user modules named `time.ty`, `process.ty`, or `signal.ty` are unaffected; one module cannot bind both a user module and a standard module under the same name without `as`.
3. **Runtime changes that every native program sees**: `SIGPIPE` is ignored, but a closed standard output or standard error still ends the program with status 141 (§4.4 #2), so `prog | head` behaves as before. Closed standard descriptors are reopened on `/dev/null` (§4.4 #5), so output to a closed stream is discarded as before, now without a failed system call. Only programs that call C see a difference (§4.4 #3), and no such program exists yet, because `RFC-0007` is not implemented.
4. **The harness**: Clearing the environment and running in a temporary copy change nothing for existing cases, which neither read the environment nor write files; fixture files are found in the copy as in the case directory.
5. **The corpus**: No `.ty` file in the repository declares or calls `eprint` or uses any item of this RFC, so no existing case changes.

### 4.17 Cost and the zero-diff invariant

1. **Zero diff**: A program that uses none of these additions—no call that resolves to the built-in `eprint` and no use of an item of §4.1 #1—compiles to byte-identical LLVM IR, and to a byte-identical user wasm module, even if it imports a new module (an import of `std.signal` alone already makes the wasm backend reject the program, §4.5 #6). Runtime declarations are emitted only for the functions a program uses; the wasm import order follows a fixed enumeration in which existing entries keep their relative order; and `_start` and the native entry point do no new work in generated code. Existing IR and WAT snapshots do not change; only `libtyphoon_runtime.a` and `typhoon_rt.wasm` change.
2. **Compile time**: About fifteen table rows; no file is read and nothing is parsed. The budgets of `bench/compile_time.py` stay as they are.
3. **Start-up**: `ty_rt_init` adds one `sigaction` and three `fcntl` calls, on the order of a microsecond.
4. **Run time**: `eprint` costs its formatting plus one `write`, and one more when standard output has pending output: the order of Go's `fmt.Fprintln(os.Stderr, ...)`, which also writes standard error unbuffered. At the `H3` target of 3,000 requests per second, one log line per request is 3,000 system calls per second. A clock reading allocates nothing and normally makes no system call. `env.get` costs one lookup and one allocation. `list_dir` costs one allocation per name plus an O(n log n) sort. `write_text` and `write_bytes` copy nothing natively; on wasm the host copies the data once. Programs that use none of this run the same code as before, apart from start-up, so the Go-comparison benchmarks are unaffected.
5. **Size and the single binary**: The native runtime uses only C library functions it already links (`clock_gettime`, `getenv`, `opendir`, `sigaction`, and the like), so no dependency is added and the check of `bench/compile_time.py --check` is unaffected. Linking does not strip unused sections (`RFC-0006` §4.13 #2), so the new runtime code, including directory reading, sorting, and signal handling, may appear in every native binary; the implementation PR reports the sizes of `libtyphoon_runtime.a`, `typhoon_rt.wasm`, and a native hello-world binary before and after.

### 4.18 Relationship to other RFCs

1. **`RFC-0006`**: This RFC extends its table, its standard-input buffer, its error messages (with verbs, §4.11), its host interface, its two-backend rule (§4.14), and its harness (§4.15), and designs the items its §4.15 #1 and #5 left for later.
2. **`RFC-0007`**: `std.signal` uses its native-only mechanism (§4.5 #6–#7); `io.flush()` lowers to its flush export (§4.12 #2); flushing before writes to standard error adds one flush point beside its flush before C calls, and both keep its statement that standard error is unbuffered (`RFC-0007` §4.8 #4). Ignoring `SIGPIPE` in every program goes beyond `RFC-0007` §4.9 #4, which expected a future network library to do so, and changes what C code sees (§4.4 #3).
3. **`RFC-0008`**: This RFC appends no `IoError` kind, so `RFC-0008` §4.5 #4's plan for `IoErrorKind` is unaffected. Exit statuses are plain `int` values and need no `enum`.
4. **`RFC-0009`**: `write_bytes`, `read_stdin_bytes`, `io.write`, and `io.write_err` take or return `bytes`, and the two output functions join the `bytes | str` parameters of its §4.4 #1. A function that only reads its argument receives a data pointer and a length, as its §4.9 #5 anticipated. Reading a socket into a buffer and compound assignment remain for later RFCs.
5. **Later RFCs**: The network RFC of milestone `H2` builds its event loop on `EPIPE` instead of `SIGPIPE` (§4.4 #3), on `poll` returning `EINTR` (§4.5 #5), and on the internal pipe of §4.5 #4, which it adds to its `poll` set. The RFC that starts subprocesses adds them to `std.process`, restores `SIGPIPE` in children (§4.4 #4), and passes each child's environment explicitly rather than through an `env.set` (§6.6).

### 4.19 Future possibilities

Each item below is additive: this RFC rejects the call it would use or gives it no meaning, so adding it later breaks no program.

- **File metadata**: `fs.stat(path) -> Result<FileInfo, IoError>`, with `size()`, `modified_ns()`, and, once `enum` exists, `kind()` (§6.2 Option S2).
- **More file operations**: Appending (`fs.append_text`, `fs.append_bytes`), atomic replacement through a temporary file and a rename, creating and removing directories, removing and renaming files. A self-hosted driver needs to create directories, so that work is expected with the subprocess RFC.
- **More environment**: `env.vars()` for all variables, and setting variables for a child process through the subprocess RFC.
- **Time**: `time.sleep` natively, and calendar functions written in Typhoon.
- **Signals**: More signals, a way to wait for one, and handlers in Typhoon once function values exist.
- **Output**: A line-buffered mode for standard output, and `sep` and `end` for `print` and `eprint` together.
- **Input**: Reading standard input line by line as `bytes`.
- **`IoError`**: Reasons for conditions that are `other error` today—no space, a read-only file system, a closed pipe, not a directory—and `kind()` (`RFC-0006` §4.5 #6).

### 4.20 Golden tests and verification

Every case is added by this RFC's implementation PR and runs in CI when it is added: natively, and for `tests/run` cases also on `wasmtime`, except the native-only cases of §4.15 #6, whose wasm pass checks the rejection. The golden summary in CI reports `0 ignored`. No case is a placeholder tagged with a later milestone.

1. **Golden cases**:
   - **`tests/run`, output**: `eprint` with no arguments, one, and several, of every printable type, including containers and a struct with `@derive(Repr)`, asserted with `# stderr-exact:`; `print`, `eprint`, `io.write`, and `io.write_err` alternating, with `str` and `bytes` arguments and empty values, asserted with `# expect:` and `# stderr-exact:`; `io.flush()`; a user function named `eprint` called instead of the built-in, and a directory case that imports a function as `eprint`.
   - **`tests/run`, exit**: `process.exit` with 0, 3, and 255, from `main` and from a nested function, inside a `main` that returns `Result` (no `error:` line), after `io.write("partial")` without a newline (the output appears), after `import std.process.exit as quit`, and as the diverging branch that narrows `if r is Err { ... }`; codes -1 and 256, asserting `# exit: 101` and `# stderr-exact: panic: exit code must be in range(0, 256)`.
   - **`tests/run`, environment**: a variable from `# env:`, an unset one, an empty value, a value containing `=`, and names that are empty or contain `=` or a NUL byte, all giving `None` where §4.6 #2 says.
   - **`tests/run`, time**: the relations of §4.15 #5.
   - **`tests/run`, files** (directory cases): `write_text` and `write_bytes` read back with `read_text` and `read_bytes`; a long write followed by a shorter one, which shows truncation; a missing parent directory (`not found`); a directory as the target (`is a directory`); a path containing a NUL byte; `list_dir(".")`, whose sorted result includes a hidden fixture, the case's `.ty` files, and the files the case wrote; `list_dir` of a file and of a missing path; `exists`, `is_file`, and `is_dir` on a file, a directory, a missing path, `.`, and a path with a NUL byte; and `?` in `main`, asserting `# stderr-exact: error: IoError("write ...")`.
   - **`tests/run`, standard input**: `read_stdin_bytes` alone, after `read_line`, twice in a row, and with a `# stdin-file:` fixture that is not UTF-8.
   - **`tests/run`, signals**: `catch_shutdown()` called twice and `shutdown_requested()` returning `False`, with `# wasm: error only available on the native target`; a directory case whose only call of a `std.signal` item is in another module's function that `main` never calls, which the wasm backend still rejects (`RFC-0007` §4.10 #1).
   - **`tests/fail`**: `process.exit(1)` used as a value; `io.write(1)`; `fs.write_bytes(p, "text")`; an unused `fs.write_text(...)`; a local named `time` after `import std.time`; a constant named `eprint` before a call of `eprint(...)`; `eprint(x=1)`; `import std.process.spawn`; and `import std.os`, whose note lists the six standard modules.
2. **Driver tests** (Unix):
   - **Shutdown**: a program that calls `catch_shutdown`, prints a line when ready, and loops until `shutdown_requested()`; the test waits for the line, sends `SIGTERM`, and expects the program's final line and status 0. The same with `SIGINT`; and with two signals, expecting status 143.
   - **Closed pipe**: a program that prints in a loop, with standard output connected to a pipe whose read end the test closes after the first line, expects status 141 and nothing on standard error, natively and under Node.js.
   - **Closed descriptor**: a program started with descriptor 1 closed writes a file with `write_text`, prints a line, and reads the file back to standard error; the file holds only what was written.
   - **Flush**: a program that writes a prompt with `io.write`, calls `io.flush()`, and then waits on standard input; the test reads the prompt before it sends input, with a timeout.
   - **Conditions the golden suite cannot express**: writing to a file without permission (skipped when running as root), and, on Linux, a directory entry whose name is not UTF-8, created at run time (macOS file systems reject such names).
   - **`typhoon run`**: `SIGINT` sent to the process group of `typhoon run` while it runs a program that catches the signal; `typhoon run` exits with the program's status instead of dying first.
3. **Raw bytes**: `crates/driver/tests/wasm_vs_native.rs` gains a program that writes bytes that are not UTF-8 with `io.write` and `io.write_err`, interleaved with `print` and `eprint`, and compares the raw bytes of both streams natively and under `wasmtime`. The Node.js smoke test of `RFC-0006` §4.12 #6 gains the same program, run once with separate streams and once with both on one pipe; programs that read a variable set by the test, write and list files, and exit with status 3; and a run through the loader without file-system options, the playground's configuration, expecting `not supported on this host`, `False`, and `None`.
4. **Runtime unit tests**: Message verbs; sorting and the UTF-8 check of directory names; the name checks of `env.get`; the range of `process.exit`; the conversion of §4.7 #2; the pending-result protocol of §4.13 #2; and the flush before writes to standard error, including that nothing is written when no output is pending.
5. **Snapshots**: Existing IR and WAT snapshots show zero diff (§4.17 #1). New snapshots pin the lowering of `eprint` and of `process.exit` (the call followed by `unreachable`).
6. **Gate**: Full CI (`fmt`, `clippy`, build, native and `wasmtime` golden tests), zero diff in existing snapshots, `web/build.sh`, `bench/compile_time.py --check`, the Go-comparison benchmarks with no regression, and `0 ignored` in the golden summary.

### 4.21 Superseded decisions and documentation updates

Upon acceptance, these sections are updated:

- **`docs/DESIGN.md` §4.6**: `eprint` beside `print`; the standard library modules and their new items.
- **`docs/DESIGN.md` §6.2.1**: #1 lists the 14 host imports; #2 the loader's new options; #5 and the paragraph after it the rule of §4.14.
- **`docs/DESIGN.md` §7.1**: `# env:`, the cleared environment, and the temporary working directory of §4.15.
- **`docs/DESIGN.md` §8**: The `H1` row references this RFC.
- **`RFC-0006`**: §4.1 #4 (the six modules in the note), §4.5 #4–#5 (the verbs of §4.11), §4.11 (the rule of §4.14), §4.12 #2 (each run uses a temporary directory), and §4.15 #1 and #5 (the items designed here).
- **`RFC-0007`**: §4.8 #3 (the flush points of §4.2 #6) and §4.9 #4 (`SIGPIPE` is ignored by every program, §4.4).
- **`RFC-0009`**: §4.4 #1 (`io.write` and `io.write_err` also take `bytes | str`) and §4.9 #5 (the functions it left to the next standard library RFC are designed here).
- **README**: The playground and WebAssembly sections describe standard error, the playground's empty environment, and its missing file system.

## 5. Drawbacks

1. **A new global name**: `eprint` takes a built-in name, which user code can still shadow (§4.16 #1), and gives a second way to write to standard error beside `io.write_err`.
2. **No line buffering**: A program that prints progress to standard output must call `io.flush()` to have it seen before its buffer fills, even on a terminal; Python and C flush a terminal at every newline.
3. **Overlapping statuses**: Statuses 1 and 101 can come from the runtime or from `process.exit`, so the number alone does not say what happened.
4. **`SIGPIPE` for everyone**: Ignoring it is a process-wide change: C code no longer dies on a closed pipe, and children inherit the ignored disposition unless whoever starts them resets it (§4.4 #4).
5. **Polling only**: A shutdown request is seen only when the program checks the flag, not while it blocks in a read; and signals exist only natively.
6. **Simple file writes**: Writes are neither atomic nor durable, and there is no appending and no creating directories yet.
7. **Awkward directory errors**: `list_dir` of a file reports `not found`, because `RFC-0006` §4.5 #4 maps `ENOTDIR` there; and one name that is not UTF-8 makes the whole listing fail.
8. **Silent queries**: `exists`, `is_file`, and `is_dir` turn every error into `False`, so `False` does not prove that nothing is there.
9. **Time without sleep or calendar**: No `sleep` and no dates; clock resolution depends on the host; and golden tests can assert only relations between readings.
10. **More host imports**: Every wasm host must provide 14 imports, and the generated `<stem>.js` grows.
11. **Stricter tests**: Golden cases cannot rely on any environment variable of the machine that runs them, and each run copies its case directory.

## 6. Alternatives

§6.1–§6.2 correspond to the two review questions in §7 (with matching option codes `E1`–`E3` and `S1`–`S2`). §6.3–§6.13 record choices settled by this RFC (marked *Chosen*); they are not open questions unless reopened during review.

### 6.1 Writing to standard error

- **Option E1 (Recommended): A built-in `eprint(...)`** that formats like `print` (§4.2 #2), plus `io.write_err` for raw bytes. *Strengths*: As short as Rust's `eprintln!`, and the same arguments and formatting as `print`, so an error line needs neither an import nor hand-made formatting. The implementation reuses `print`'s lowering and the `repr` capture. *Trade-offs*: One more global built-in name (§5 #1), which, like `print`, user definitions can shadow.
- **Option E2: `io.eprint(...)`**. *Strengths*: No global name; standard-library items stay under `std`. *Trade-offs*: Standard functions have fixed signatures (`RFC-0006` §4.7 #2), so the table needs a variadic special case accepting any printable types; every program needs `import std.io` before it can report an error.
- **Option E3: `io.write_err(s)` only**. *Strengths*: The smallest addition. *Trade-offs*: Every line is built by hand with an f-string and `"\n"`, so printing two values to standard error reads nothing like printing them to standard output.

### 6.2 File metadata

- **Option S1 (Recommended): `exists`, `is_file`, and `is_dir` returning `bool`** (§4.9 #4). *Strengths*: What both planned uses need—a server checks that a requested path is a file, and a driver checks tool paths—with no new type, no `Result` to handle, and deterministic answers in the playground. *Trade-offs*: Narrower than "file metadata" in the `H1` row of `docs/DESIGN.md` §8; no sizes or times, so `Last-Modified` and `ETag` headers need a later addition.
- **Option S2: S1 plus `fs.stat(path) -> Result<FileInfo, IoError>`**, where `FileInfo` is an opaque built-in type in `RFC-0006` §4.5 #1's family with `size()` and `modified_ns()`, and later `kind()` once `enum` exists. *Strengths*: Complete metadata now. *Trade-offs*: A second opaque type, its methods, a wider host import, and tests, with no planned use before the server needs caching headers; it can be added later without breaking anything (§4.19).

### 6.3 Module layout (Chosen)

- **Option A1 *(Chosen)*: By topic**: output, flushing, and binary standard input in `std.io`; `get` in `std.env`; writing, listing, and file types in `std.fs`; and the new `std.time`, `std.process`, and `std.signal` (§4.1). *Strengths*: `RFC-0006` §6.1 chose this layout, and its §4.15 #2 and #5 left room for these names; Python uses `time` and `signal`, Rust and Node.js use `process.exit`, and subprocesses later join `std.process`. *Trade-offs*: Three more modules, and more imports in a program that uses several services.
- **Option A2: One `std.os`**. *Trade-offs*: `RFC-0006` §6.1 rejected it: unrelated services accumulate in one module.
- **Option A3: Signals in `std.process`**. *Strengths*: One module fewer. *Trade-offs*: Mixes native-only items with items both backends support, so the module could not be marked native-only as a whole.

### 6.4 Raw output and flushing (Chosen)

- **`io.write` accepts `bytes | str`** rather than one type, following `RFC-0009` §6.2's decision that a `str` stands for its UTF-8 bytes in parameters that only read bytes; a `str` literal is then written without making a `bytes` value.
- **No `Result`**: A `Result` from `write` would have to be handled at every call (`RFC-0004` §4.5 #2), and `print`, which writes the same stream, already ignores errors; a closed pipe still ends the program (§4.4 #2).
- **Explicit `flush` rather than line buffering**: Line buffering on a terminal (C, Python) gives one rule for terminals and another for pipes, which `RFC-0006` §6.3c rejected for reading. Services log to standard error, which is unbuffered, and other programs call `flush`.
- **Flush before every write to standard error**: The merged streams follow program order on both backends at the cost of one check per write; without it, a native program's buffered output would appear after later error lines, unlike under wasm.

### 6.5 Exit (Chosen)

- **Option X1 *(Chosen)*: A diverging statement that panics outside 0–255** (§4.3). *Strengths*: Narrowing and the absence of a trailing `return` work as for `panic`; the backends cannot differ; a failure never becomes a success by truncation. *Trade-offs*: A program cannot pass along a status from a wider source without checking it first.
- **Option X2: Keep the low eight bits**, as Python and Go do on Unix. *Strengths*: Never panics. *Trade-offs*: `exit(256)` reports success, and the wasm hosts, which report the full value, disagree with the native binary.
- **Option X3: An ordinary function returning `None`**. *Strengths*: No special statement. *Trade-offs*: Every call needs a `return` or an unreachable path after it, and narrowing cannot use it.

### 6.6 Environment variables (Chosen)

- **U+FFFD for values that are not UTF-8** (§4.6 #3), as for arguments (`RFC-0006` §6.6 Option N1). Returning `None` would say that a variable is missing when it is present, and a `Result` would make every lookup handle an error that almost never occurs.
- **No `set` or `remove`**: `setenv` is not safe while another thread reads the environment, which matters once the runtime has threads (`docs/DESIGN.md` §9 #3), and the planned use for it, a child's environment, is better passed explicitly when the child is started.
- **`None` for impossible names** (empty, `=`, NUL) without asking the host, so every host answers alike.

### 6.7 Time (Chosen)

- **Option T1 *(Chosen)*: Python's four functions** (§4.7). *Strengths*: `float` seconds are easy to read and compute with; `int` nanoseconds are exact for time stamps and durations. *Trade-offs*: Four names for two clocks.
- **Option T2: Integer nanoseconds only**, as Go and Rust expose them. *Trade-offs*: Every use divides by hand, unlike Python.
- **Option T3: `float` seconds only**. *Trade-offs*: Rounding, about a quarter of a microsecond today, in time stamps and in durations computed from them.
- **No `sleep`**: §4.7 #6. A native-only `sleep` remains possible later (§4.19).
- **No test clock**: A hook that replaces the clocks in tests would be a backdoor in every production binary; golden cases assert relations instead (§4.14 #2).

### 6.8 Signals (Chosen)

- **Option G1 *(Chosen)*: `catch_shutdown()` and a polled flag, native only** (§4.5). *Strengths*: Covers what services and command-line tools need—stopping cleanly after `docker stop` or Ctrl-C—without function values or signal constants; a second signal always stops the program; the internal pipe prepares the event loop. *Trade-offs*: Programs must poll (§5 #5); other signals cannot be caught.
- **Option G2: A general `signal.catch(n)` and `signal.received(n)`**. *Trade-offs*: Needs signal constants, which want an `enum`, and invites signals whose default actions should not be overridden.
- **Option G3: The same API on wasm, with a flag that is never set**. *Strengths*: The same program builds for both targets. *Trade-offs*: A function whose answer differs by host would be a third permitted difference in `RFC-0006` §4.11, which allows only two; `RFC-0007`'s native-only mechanism exists for exactly this case.

### 6.9 `SIGPIPE` (Chosen)

- **Option P1 *(Chosen)*: Ignore it in every program, and raise it on `EPIPE` from standard output or standard error** (§4.4), as Go does. *Strengths*: `prog | head` behaves as before, while sockets and FIFOs report errors. *Trade-offs*: A process-wide change that children inherit (§5 #4).
- **Option P2: Leave the default**, and let the network library use `MSG_NOSIGNAL` or `SO_NOSIGPIPE` on its sockets. *Strengths*: No global change. *Trade-offs*: A write to a FIFO through `fs.write_text`, and C code writing to sockets, would still kill the process.
- **Option P3: Ignore it everywhere, and let writes to standard output fail**, as Rust does (its `println!` then panics). *Trade-offs*: `prog | head` would end with a `panic:` line, or, with errors ignored as `print` ignores them, keep running after its reader has gone.

### 6.10 Writing files (Chosen)

- **Create or truncate, without atomicity or `fsync`**, as Python's `Path.write_text`, Go's `os.WriteFile`, and Rust's `fs::write` behave. An atomic variant (write a temporary file, then rename it) and appending are separate, later functions (§4.19), so their names stay free.
- **No parent directories**: Creating them silently hides mistakes in paths; directory creation is a separate operation.
- **`write_bytes` accepts only `bytes`**, pairing with `read_bytes`; text goes through `write_text`.

### 6.11 Listing directories (Chosen)

- **Names only**, like Python's `os.listdir`, rather than entries with types, which would need an entry type; `is_dir(path + "/" + name)` answers the common question.
- **Sorted by the runtime**: File systems and hosts return entries in different orders, so an unsorted result would break the two-backend rule and make output unstable.
- **`Err` for a name that is not UTF-8** (§4.9 #2), rather than skipping it (as today's compiler does when it lists module directories) or replacing its bytes, consistent with `RFC-0006` §6.6 Option N1's strict reading of files.

### 6.12 WebAssembly host interface (Chosen)

- **Option H1 *(Chosen)*: Six more custom imports** (§4.13). *Strengths*: Small and synchronous; the loader stays one dependency-free file and the harness keeps plain `wasmtime` functions. *Trade-offs*: Still not runnable on WASI-only runtimes (`RFC-0006` §5 #6).
- **Option H2: Move to WASI preview 1**, which has `environ_get`, `clock_time_get`, `path_open`, `fd_readdir`, `path_filestat_get`, and `proc_exit`, though no signals. *Trade-offs*: The costs of `RFC-0006` §6.9 Option H2 remain: browsers need a shim, ending the dependency-free loader; the harness needs `wasmtime-wasi`; and file access follows preopened directories. Nothing planned runs on a WASI-only runtime, since services run natively.

### 6.13 Smaller choices (Chosen)

- **`read_stdin_bytes` only**, without a `read_line_bytes`: binary input is split with `bytes.find`, and line-oriented text uses `read_line`.
- **The playground's labels** come from the status together with the last line on standard error (§4.13 #7). A runtime export reporting why the program ended would be exact, but a native program's caller sees only the status and the output, and the playground now classifies runs the same way.
- **`typhoon run` ignores `SIGINT`** while the program runs (§4.5 #8), rather than forwarding signals or replacing itself with the program, which would leave the temporary binary behind.

## 7. Unresolved questions

Each question below has a recommended answer; trade-offs are detailed in §6:

1. **Writing to standard error (§6.1)**: **E1 (Recommended)** a built-in `eprint(...)` formatted like `print`, with `io.write_err` for raw bytes vs. **E2** `io.eprint(...)`, which needs `import std.io` vs. **E3** `io.write_err(s)` only, with lines built by hand? If E2 or E3 is chosen, §4.2 #2, §4.12, and §4.16 #1 are revised before acceptance.
2. **File metadata (§6.2)**: **S1 (Recommended)** `exists`, `is_file`, and `is_dir` only, with `stat` added when a use needs it vs. **S2** also `fs.stat(path)` returning an opaque `FileInfo` with `size()` and `modified_ns()` now? If S2 is chosen, §4.9, §4.12, and §4.13 gain the type, its runtime functions, and a wider `host_stat`.

**To verify during implementation.** The following points have not been checked yet. The implementation PR reports them, and a result that contradicts this RFC reopens the corresponding detail:

- What the Rust standard library's start-up does on Unix in the current toolchain—ignoring `SIGPIPE`, reopening closed standard descriptors, installing a stack-overflow handler—and that `std::process::Command` restores `SIGPIPE` in children, which §4.4 follows and relies on.
- That `poll` returns `EINTR` on Linux and macOS when a handler installed with `SA_RESTART` runs, with a runtime unit test that interrupts `poll` with a signal (§4.5 #5).
- That a program running as process 1 in a container receives `SIGTERM` through its handler, and that `docker stop` ends it within 2 s with status 0, measured in the container test of milestone `H3`.
- Under Node.js: that the CI version passes `i64` imports as `BigInt`; how `process.env` decodes values that are not UTF-8, compared with §4.6 #3; how `fs.writeSync` reports `EPIPE` on descriptors 1 and 2; and that `readdirSync` with `encoding: "buffer"` returns names unchanged, each checked by the smoke test.
- That neither the native collector nor macOS's dynamic loader needs any environment variable, by running the golden suite in a cleared environment on both CI platforms (§4.15 #2).
- Which reason opening a directory for writing and listing a file produce on Linux, macOS, and Node.js (`is a directory` and `not found` in §4.8 #5 and §4.9 #3).
- The size growth of `libtyphoon_runtime.a`, `typhoon_rt.wasm`, and a native hello-world binary (§4.17 #5), and the cost of one `eprint` per request in the `H3` load test (§4.17 #4).

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | TBD |
| **Status** | Draft |
| **Outcome** | Pending review of §7 questions 1–2. |
| **Decision rationale** | Pending. |
