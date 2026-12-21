# RFC-0010: Standard Library Services: Output, Exit Status, Environment, Time, Signals, and Files

- **RFC Number**: 0010
- **Title**: Standard Library Services: Output, Exit Status, Environment, Time, Signals, and Files
- **Status**: Accepted
- **Start Date**: 2026-12-13
- **Decision Date**: 2026-12-13
- **Depends on**: RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59)), RFC-0005 (Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60)), RFC-0006 (Accepted, [#69](https://github.com/Kilerd/typhoon/pull/69)), RFC-0009 (Accepted, [#74](https://github.com/Kilerd/typhoon/pull/74))
- **Related**: RFC-0007 (C Foreign Function Interface, Accepted, [#70](https://github.com/Kilerd/typhoon/pull/70)), whose native-only mechanism `std.signal` uses (§4.5 #6) and whose flush before C calls joins the flush points of §4.2 #6; RFC-0008 (Enums and Pattern Matching, Accepted, [#72](https://github.com/Kilerd/typhoon/pull/72)), whose plan for `IoErrorKind` this RFC leaves unchanged (§4.18 #3)
- **Implementation Order**: After RFC-0006 and RFC-0009 are implemented: this RFC extends RFC-0006's standard library table, standard-input buffer, error messages, host interface, and golden harness, which are implemented ([#73](https://github.com/Kilerd/typhoon/pull/73)), and passes `bytes` values (§4.1 #2). RFC-0007 and this RFC do not block each other: `std.signal` needs RFC-0007's native-only mechanism (§4.5 #7), and `io.flush()` lowers to its flush export (§4.12 #3); whichever of the two implementations lands first adds them. Independent of RFC-0008. Scheduled in milestone `H1` of `docs/DESIGN.md` §8
- **Tracking**: [#75](https://github.com/Kilerd/typhoon/pull/75)

## 1. Summary

This RFC adds the operating-system services that a long-running program and a command-line tool need beyond `RFC-0006`'s inputs, as built-ins and standard library items:

1. **Standard error and raw output**: A built-in `eprint(...)` prints like `print` to standard error (§7 question 1). `io.write` and `io.write_err` write a `str` or `bytes` value unchanged, without a newline, and `io.flush()` flushes standard output. Standard error is unbuffered, and standard output is flushed before every write to standard error and every file-system operation, so when the two streams share one destination they interleave in program order on both backends.
2. **Exit status and process start-up**: `process.exit(code)` ends the program with a status from 0 to 255; like `panic`, it is a statement that diverges. The native runtime now ignores `SIGPIPE`, so a write to a pipe or socket whose reader has gone fails instead of killing the process; a write to standard output or standard error whose reader has gone still ends it (`prog | head` behaves as before), even when the program runs as process 1 of a container. The runtime also reopens closed standard descriptors on `/dev/null`, and `typhoon run` leaves Ctrl-C to the program and reports a death by signal n as 128 + n.
3. **Environment and time**: `env.get(name)` returns `str | None`. The new module `std.time` provides Python's `time()`, `time_ns()`, `monotonic()`, and `monotonic_ns()`.
4. **Graceful shutdown, natively**: The new module `std.signal` provides `catch_shutdown()` and `shutdown_requested()`. After the first call, a first `SIGTERM` or `SIGINT` sets a flag that the program polls, and a second one ends the process. The module is native-only: the wasm backend and the playground reject it at compile time, through `RFC-0007`'s mechanism.
5. **Files and directories**: `fs.write_text` and `fs.write_bytes` create or truncate a file; `fs.list_dir` returns the sorted names in a directory; `fs.exists`, `fs.is_file`, and `fs.is_dir` query file types (§7 question 2); and `io.read_stdin_bytes()` reads the rest of standard input as `bytes`. Errors reuse `IoError` with the new verbs `write` and `list` and no new reasons.

The two-backend rule counts environment variables and clock readings among a program's inputs, the WebAssembly runtime gains six host imports and reports why a program ended, the golden harness gains `# env:` and runs every case in a cleared environment and a temporary directory, and a program that compiles both before and after this RFC, with its names resolved as before, compiles to byte-identical LLVM IR and user WebAssembly modules (§4.17 #1). Design options are compared in §6; the questions left for review are in §7.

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

All examples use the accepted syntax and library of `RFC-0001`–`RFC-0009`, of which `RFC-0009`'s `bytes` is accepted but not yet implemented; only the built-in `eprint` and the standard library items of §4.1 are new. Each subsection is a separate program. Shell sessions show the command and what it prints, and say which lines go to standard error.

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

`eprint` formats its arguments exactly as `print` does and writes the line to standard error. Standard error is not buffered, and the runtime flushes standard output before every write to standard error, so when both streams go to the same file, pipe, or terminal (`2>&1`), the lines appear in the order the program wrote them. A log collector that captures the two streams separately, as a container runtime does, may still display them in another order. `io.write` writes a `str` or a `bytes` value exactly as it is, without a separator or a newline; it is the first way to write bytes that are not valid UTF-8, which `print` always shows as an escaped `b"..."` literal. Standard output stays buffered: a program that wants a partial line or a progress report seen before its buffer fills calls `io.flush()`, while log lines written to standard error appear at once.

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

With a file `notes.txt` of three lines, each ending in a newline:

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

Built with `typhoon build index.ty` and started as `./index logs/*.txt`, the program reads every file and prints its summary. If it receives `SIGTERM` (as `docker stop` sends) or `SIGINT` (Ctrl-C) while it runs, it finishes the file it is reading; if files remain, it writes the `shutdown requested` line to standard error and skips them. Either way it prints its summary for the files it has read and exits with status 0. A second signal ends it at once, with the status a shell reports for that signal (143 or 130), so a program that stops checking can always be stopped. Signals cannot be delivered to a WebAssembly program, so the wasm backend rejects the program:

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

1. **Two streams**: Standard output is buffered as `RFC-0006` §4.3 #7 specifies: natively in a 64 KiB buffer, and on wasm in a buffer drained at the end of every call that writes to it (`print` and `io.write`). Standard error is not buffered: each call that writes to it hands its bytes to the operating system or the host before it returns. `eprint` and `io.write_err` write their bytes with one request: natively one `write` system call when the system accepts every byte at once, and otherwise as #9 specifies, and on wasm one `host_write(2, ...)`. The runtime's own `panic:` and `error:` lines may be written in several pieces, as today, so that reporting a panic never allocates, even when memory is exhausted; the `trap:` line belongs to the host.
2. **`eprint(...)`**: A built-in function that takes the arguments `print` takes and formats them exactly as `print` does (`docs/DESIGN.md` §4.6): any number of positional arguments, each of a type that `print` accepts, separated by one space and followed by a newline. Its type checking, diagnostics, and result are those of `print`, so `eprint(x=1)` reports ``the builtin `eprint` does not take keyword arguments``. Its steps are:
   - **Evaluation**: The arguments are evaluated from left to right, and their values kept, before anything is assembled, as `print` already evaluates all its arguments before it writes anything. Output that an argument expression prints goes to standard output as usual, and a `?` in an argument that returns early leaves nothing behind.
   - **Assembly**: The runtime then starts a line buffer and renders the values into it with `print`'s formatting. A struct's `__repr__` runs as it does for `print`, with the buffer suspended (`docs/DESIGN.md` §3.11), so what the `__repr__` itself prints goes where it would go during `print`, and an `eprint` inside it writes its own line first. A panic or a `process.exit` during assembly discards the partial line.
   - **Writing**: The finished line, newline included, is written in one request (#1). A line of at most `PIPE_BUF` bytes (512 on macOS, 4096 on Linux) is therefore never interleaved with lines that other processes write to the same pipe.
3. **`io.write(data)` and `io.write_err(data)`**: Write the bytes of `data` unchanged, with no separator and no newline: `io.write` to standard output, through the same buffer as `print`, and `io.write_err` to standard error, like `eprint`. An empty `data` has no effect. Neither returns a `Result`: their writes follow #9, so they wait for a full pipe, end the program on a closed one (§4.4 #2), and otherwise ignore write errors, like `print`.
4. **Order between the streams**: Before every write to standard error—by `eprint`, `io.write_err`, a `panic:` message, or the `error:` line of a `main` that returns `Err` (`RFC-0004` §4.4 #6)—the runtime flushes standard output if any output is pending. When nothing is pending this costs one load and branch, as `RFC-0007` §4.8 #3's flush export does. The `panic:` and `error:` paths already flush first; this rule extends their behavior to every write to standard error. Consequently, when standard output and standard error refer to the same file, pipe, or terminal, the merged bytes follow program order, natively and on wasm alike (§4.14 #1). The rule says nothing about two destinations that a third party merges, such as a container runtime that captures the streams separately.
5. **`io.flush()`**: Writes out any pending standard output; natively that is one `write` when output is pending and nothing otherwise. On wasm the runtime's buffer is already empty after every call (#1), so `flush` has nothing to do; hosts deliver output when they receive it, and the playground batches it for display (`RFC-0006` §4.11, permitted difference 2). `io.flush` does not flush the C library's buffers, which C code flushes itself (`RFC-0007` §4.8 #3).
6. **Flush points**: Natively, standard output is written out when its buffer fills; before each refill of the standard-input buffer (`RFC-0006` §4.3 #7); before each C call (`RFC-0007` §4.8 #3); before each write to standard error (#4); before each operation of `std.fs`, reading included (#8); at `io.flush()`; at `process.exit` (§4.3 #2); and when the program ends by returning from `main`, by a panic, or by an `Err` from `main`. There is no line buffering, whether or not standard output is a terminal (§6.4). `RFC-0006` §4.3 #7's statement that the runtime may flush at any time still holds, and programs must not rely on output staying buffered.
7. **Endings that lose output**: A process killed by a signal that it does not catch loses its pending standard output, as a C program loses the contents of its `stdio` buffers. This includes the second shutdown signal (§4.5 #3) and a closed standard stream (§4.4 #2). Exits through `process.exit`, a panic, or the end of `main` always attempt to write the pending output; output whose write fails for another reason, such as a full disk, is lost without an error, as it is for `print` (#9).
8. **Standard output before file operations**: Before each operation of `std.fs`—reading, writing, listing, or querying a file—the runtime flushes standard output if any output is pending, at the cost of #4. Standard output may itself be one of the files the program reads or writes (`prog > out.txt` followed by `fs.write_text("out.txt", ...)`), and on wasm its bytes have already reached the host when the operation starts. The flush gives the native backend the same order, so both backends leave the same file contents and observe the same file states (§4.14 #5).
9. **How the standard streams are written**: Every write that the runtime makes to standard output or standard error—a flush, the line of an `eprint`, an `io.write_err`, each piece of a `panic:` or `error:` line—follows one policy, on both backends:
   - **Partial writes**: When the system accepts fewer bytes than requested, the rest is written next.
   - **`EINTR`**: The write is retried.
   - **`EAGAIN`**: The descriptor is in non-blocking mode, which another process sharing it may have set, and cannot take more bytes yet, for example because it is a full pipe. The runtime waits until it can write and retries, so the write behaves as on a blocking descriptor: a full pipe makes the program wait for its reader, and no output is dropped. This is the rule that `RFC-0006` §4.3 #6, as updated, applies to reading standard input. Natively the runtime waits in `poll` for `POLLOUT`, retrying `poll` on `EINTR`, and retries the write whenever `poll` returns, whatever it reports: a reader that closes the pipe during the wait can make `poll` report only `POLLERR` (`poll(2)`), and the retried write then fails with `EPIPE`, so the runtime never waits for a `POLLOUT` that cannot come. Node.js has no synchronous way to wait for a descriptor, so the generated `<stem>.js` sleeps for a short interval and retries (§4.13 #6).
   - **`EPIPE`**: The process ends by `SIGPIPE` (§4.4 #2).
   - **Any other error, and no progress**: A write that fails with any other error, or that accepts none of a non-zero number of bytes without reporting an error, is a failed write. The rest of that request is discarded, and the program continues, as `print` ignores write errors today.

   The policy decides what happens to each request, not how output is divided into requests, which is flush timing (`RFC-0006` §4.11, permitted difference 2). Both backends therefore wait in the same situations, and a failed write may lose different amounts of output on each (§4.14 #6). On wasm, each request is one `host_write` call, and the host applies the policy (§4.13 #5–#6); the `wasmtime` harness captures output in memory and never meets these conditions. Writes to files through `std.fs` follow §4.8 instead.

### 4.3 `process.exit` and exit statuses

1. **A diverging statement**: `process.exit(code)` is valid only as an expression statement, like `panic` (`RFC-0004` §4.6 #2). It diverges, so no `return` is needed after it, and a branch that ends with it is ignored when narrowing joins branches (`RFC-0004` §4.3 #6), as `panic` is. Used as a value, it reports ``` `process.exit(...)` can only be used as a statement``` (label: ``` `exit` produces no value```). What makes a call diverge is the item it resolves to, not its spelling: after `import std.process.exit as quit`, `quit(3)` diverges too, while a user function named `exit` is an ordinary function.

   > **Note**: [RFC-0015](0015-semicolons-and-block-values.md) §4.5 #2 extends this rule, as for `panic`: a call that resolves to `std.process.exit` may also be a block's tail, where the block diverges. It stays invalid inside other expressions, and no `Never` type is added.

2. **Behavior**: The argument is evaluated and checked (#3). Then the runtime flushes standard output and ends the process with status `code`: natively through the C library's `exit`, which runs `atexit` handlers and then flushes C's own `stdio` buffers after Typhoon's (`RFC-0007` §4.8 #2), and on wasm through `host_exit(code)`, as the existing `ty_rt_exit` does. Nothing else happens: no `error:` line is written, even in a `main` that returns `Result`, and no further Typhoon code runs.
3. **Range**: `code` must satisfy `0 <= code <= 255`. Any other value panics with `exit code must be in range(0, 256)`, so the program ends with status 101. Natively only the low eight bits of a status reach the parent (`exit(256)` reports 0), while wasm hosts report the full value, so truncating would make the backends differ and could turn a failure into success; `RFC-0007` §4.3 #5 and `RFC-0009` §4.1 #2 made the same choice for out-of-range numbers.
4. **Statuses**: A program's exit status now has these sources:

| Status | Cause | Standard error ends with |
|---|---|---|
| 0 | `main` returns, or returns `Ok(None)` | — |
| 1 | `main` returns `Err(e)` (`RFC-0004` §4.4 #6) | `error: <repr(e)>` |
| 101 | A panic | `panic: <msg>` |
| `code` | `process.exit(code)`, any value from 0 to 255 | whatever the program wrote |
| 128 + n | Natively, the process ended by signal n, as a shell and the golden harness report it: 141 for a closed standard stream (§4.4 #2), 143 and 130 for a second `SIGTERM` or `SIGINT` (§4.5 #3). Where the kernel discards the signal, the runtime exits with status 128 + n instead (§4.4 #7) | — |
| 134 | On wasm, a trap, as the host reports it (`RFC-0006` §4.11) | `trap: ...` |

   A program may use 1 and 101 itself, so a status alone does not say why a program ended, nor does its last line on standard error, which the program can also write. On wasm the runtime records the reason—an exit, a panic, or an `Err` from `main`—and the loader reports it beside the status and whether the module trapped (§4.13 #5); the playground labels runs from it (§4.13 #7). A native program's caller sees only the status and the bytes the program wrote, and this RFC does not claim that the reason can be recovered from them. A run that reaches the memory or stack limit ends in one of the ways that `RFC-0006` §4.11 lists; a run that reaches the file-size limit can end in any way, because where `SIGXFSZ` is ignored the write is an ordinary `Err` that the program may handle before it returns or calls `process.exit` (§4.14 #8). Conversely, no ending by itself means that a limit was reached, not even the endings of the memory and stack limits. In particular, a panic with a message other than `out of memory`, a death by `SIGPIPE` from a closed standard stream (§4.4 #2), a second shutdown signal (§4.5 #3), and any status chosen with `process.exit`, whatever its value, are not endings of a resource limit; §4.14 #6 and #8 say which runs the two-backend rule covers.
5. **`typhoon run`**: Propagates the program's status, and reports a program that ended by signal n with status 128 + n instead of today's 1, as the golden harness already does (`exit_status_code` in `crates/driver/src/lib.rs`). How it waits for the program while Ctrl-C is pressed is specified in §4.5 #8.

### 4.4 Runtime start-up: `SIGPIPE`, `EPIPE`, and standard descriptors

These rules concern only the native runtime; wasm hosts have neither signals nor descriptors to inherit.

1. **`SIGPIPE` is ignored**: `ty_rt_init` sets the disposition of `SIGPIPE` to "ignore". A write to a pipe or socket whose reader has gone then fails with `EPIPE` instead of killing the process.
2. **A closed standard stream still ends the program**: When a write by the runtime to file descriptor 1 or 2 fails with `EPIPE` (§4.2 #9), the runtime ends the process by `SIGPIPE` (#7), so it ends as it does today, with status 141 as a shell reports it: `prog | head` stops `prog` as before, without a `panic:` line. This covers every write the runtime makes to those descriptors, including each piece of a `panic:` or `error:` line (§4.2 #1): flushes of `print` and `io.write` output, `eprint`, `io.write_err`, the runtime's diagnostics, and the flushes of `process.exit` and the end of `main`. This is Go's rule for its standard streams.
3. **Other writes see `EPIPE`**: A write to a FIFO through `fs.write_text` or `fs.write_bytes` reports `other error` (§4.11 #2). C code called through `RFC-0007`'s FFI now receives `-1` with `errno` set to `EPIPE` from `write` or `send` on a closed pipe or socket, instead of the process being killed, as Rust and Go programs do; a later network library relies on this.
4. **Inheritance**: An ignored signal stays ignored across `exec`, so the later RFC that starts subprocesses restores the default disposition of `SIGPIPE` in the child before it executes the new program, as Rust's `std::process::Command` does. C code that starts processes through the FFI is responsible for the same.
5. **Standard descriptors**: `ty_rt_init` checks file descriptors 0, 1, and 2 with `fcntl(F_GETFD)` and opens `/dev/null` (read-write) on each one that is closed. Otherwise a program started with `>&-` could receive descriptor 1 for the next file it opens (§4.8), and `print` would write into that file. The Rust standard library's start-up does the same for Rust programs, and Typhoon binaries do not run it, because their `main` is generated by the compiler. A program can observe the change only indirectly, for example in a listing of `/proc/self/fd`.
6. **Unchanged**: No handler for stack overflow is installed; deep recursion still ends with a signal and stays at `RFC-0006` §4.11's resource boundary.
7. **Ending the process by a signal**: Where this RFC says that the runtime ends the process by signal n—`SIGPIPE` here, and a second `SIGTERM` or `SIGINT` in §4.5 #3—it performs these steps, each async-signal-safe, so that they also work inside a signal handler: it sets the disposition of n to the default action; removes n from the thread's signal mask, which may have been inherited from the parent or set while a handler runs; raises n; and, if the process is still running afterwards, calls `_exit(128 + n)`. The last step matters for process 1 of a PID namespace, the usual position of a program in a container, because the kernel discards signals sent to such a process from inside its namespace, itself included, while their action is the default (`pid_namespaces(7)`). Nothing is flushed. The parent normally sees a death by signal n; in the fallback it sees a normal exit with status 128 + n. Shells, `docker`, and the golden harness report both as 128 + n, and only a caller that inspects how the process ended (`WIFSIGNALED`) can tell them apart.
8. **Start-up order and failures**: `ty_rt_init` first checks the standard descriptors (#5), then ignores `SIGPIPE` (#1), and only then starts the collector and registers the exit hook, because the collector's start-up may itself open files (on Linux it reads `/proc/self/maps`). If `/dev/null` cannot be opened for a closed descriptor, the runtime calls `abort()`, as the Rust standard library's start-up does; no other step of this section can fail with valid arguments.

### 4.5 `std.signal`: shutdown requests (native only)

1. **`catch_shutdown()`**: From its first call on, the first delivery of `SIGTERM` or `SIGINT` does not end the process; it sets a flag. Before the first call, both signals keep the disposition and the blocked state that the process inherited, normally the default action and unblocked; later calls have no effect. The first call sets things up in this order, so that no handler can run before everything it uses exists, and a signal that arrives during the setup is handled either as before the call or as after it, never by a partial setup:
   - It blocks `SIGTERM` and `SIGINT` in the calling thread's signal mask and saves the previous mask.
   - It creates a pipe internal to the runtime, with both ends non-blocking and close-on-exec, and stores its write descriptor where the handler reads it (#4).
   - It installs one handler for both signals with `sigaction`, with `SA_RESTART` and with both signals in the handler's mask, so that neither handler can interrupt the other, and saves the previous dispositions. The handler replaces whatever disposition the process inherited, an ignored one included: a program that calls `catch_shutdown` asks for both signals.
   - It removes both signals from the thread's mask, whether or not they were blocked before the call. A parent's mask is inherited across `exec` (`signal(7)`), so without this step a program started with either signal blocked would never run its handler, and the procedure of §4.4 #7 would come too late. A signal that is pending at this point—sent during the setup, or sent while the parent's mask still blocked it, since pending signals also survive `exec`—is delivered now and counts as a first request.
   - If any step fails—for example because the process has no free descriptor for the pipe—it restores the dispositions it changed, then the saved mask, and panics with `cannot catch shutdown signals`. It closes the pipe only if it installed no handler: once it has installed one, a handler may be running on another thread (below), which must never write to a descriptor that has been closed and perhaps reused, so the pipe stays open until the process ends, which the panic brings about at once. A signal that is still pending when the setup is undone then meets the disposition it would have met without the call. If that is the default action and the saved mask does not block the signal, the process ends by the signal as soon as the mask is restored, and the panic never appears. A program that cannot be stopped cleanly therefore fails at start-up rather than later, normally with that panic.

   Typhoon code runs on one thread, which makes these calls, and the mask that they change is that thread's. Signals are sent to the process, so another thread—one that the collector may start, or one that C code starts through the FFI—can receive one at any point of the setup or of its undoing, if that thread's own mask allows. No thread is required to block the signals; instead, whatever thread receives one finds the disposition current at that moment, and every disposition it can find is complete: the previous one, or the handler, whose pipe and descriptor exist before the handler is installed and stay valid as long as a handler can run. A delivery on such a thread during a setup that then fails may set the flag, or end the process as a second request (#3), before the panic; either way the program ends.
2. **`shutdown_requested() -> bool`**: Whether the flag is set. The flag is never cleared. A call is one atomic load, with no system call.
3. **A second signal**: When `SIGTERM` or `SIGINT` arrives while the flag is already set, the handler ends the process by that signal (§4.4 #7), with status 143 or 130 as a shell reports it, also when the program is process 1 of a container. A program that has stopped checking the flag can therefore always be stopped by a second Ctrl-C or `kill`. Its pending standard output is lost (§4.2 #7); logs on standard error are not. A signal that arrives while an earlier one of the same kind is still pending may be merged with it by the kernel (`signal(7)`), so only deliveries that the handler actually receives count.
4. **The handler**: It performs only async-signal-safe operations. It saves `errno` on entry and restores it on return, so the code it interrupted sees no change. It sets the flag with one atomic swap, whose old value says whether this delivery is the first; the handler mask of #1 keeps the two signals from interleaving on one thread, and the swap keeps the decision correct when handlers run on two threads at once. On a first delivery it writes one byte to the internal pipe, through the descriptor that #1 stores before it installs the handler and never closes once a handler is installed, ignoring `EAGAIN`, because a byte already in the pipe has the same effect; on a second delivery it follows §4.4 #7. It never runs Typhoon code and never allocates. The pipe is not visible to programs and the runtime never reads it. It lets a later event loop include the pipe in its `poll` set, which closes the window between checking the flag and starting to wait; that loop drains the pipe after it wakes (§4.18 #5).
5. **Blocking calls**: Under `SA_RESTART`, a read of standard input or of a file that a signal interrupts resumes after the handler, and the runtime retries any read that still fails with `EINTR`. A program blocked in `io.read_line()` therefore sees the flag only after the read returns, when input arrives or ends. Programs that must react promptly check the flag between units of work, as §3.5 does. `poll`, which the later network library uses, returns `EINTR` when a handler runs, with or without `SA_RESTART` (§7, to verify).
6. **Native only**: Every item of `std.signal` is marked native-only in the table (`RFC-0006` §4.1 #6). Under `RFC-0007` §4.10 #1, each import of the module or of one of its items, and each call of one of its items, is a native-only use, collected over every function body as that rule specifies. The wasm backend and the playground reject a program with such a use at compile time with `RFC-0007` §4.10 #2's diagnostic: ``` `std.signal` is only available on the native target``` for an import, or ``` `signal.catch_shutdown` is only available on the native target``` for a call, with the primary label on the first use, a note counting the other uses (``the program uses native-only items at 2 more places``), and the help ``signals cannot be delivered to a WebAssembly program; build a native binary with `typhoon build main.ty` ``, or in the playground ``the playground runs WebAssembly; use the command-line compiler to handle signals``. Golden cases use `RFC-0007` §4.11 #1's `# wasm: error only available on the native target`.
7. **Who adds the mechanism**: `RFC-0007` is accepted but may not be implemented when this RFC is. The list of native-only uses, the wasm backend's rejection, the playground's check, and the `# wasm: error` directive are specified by `RFC-0007` §4.10–§4.11. Whichever implementation lands first adds them, with the kinds of use it needs, and the other adds its kinds to the same list, as `RFC-0007` §4.14 #5 arranges for the other shared pieces. If this RFC lands first, the kinds are imports and calls of native-only standard items; extern calls follow with `RFC-0007`.
8. **`typhoon run`**: A terminal sends Ctrl-C to the whole foreground process group, so today `typhoon run` would die while the program keeps running. After compiling, `typhoon run` therefore:
   - installs a handler for `SIGINT` that does nothing, right before it starts the program. A caught signal is reset to its default action in the program that `exec` starts, unlike an ignored one (§4.4 #4), so the program starts with the default action and no window exists in which Ctrl-C ends `typhoon run` but not the program. If `typhoon run` inherited `SIGINT` ignored, as a shell's background command does, it installs nothing, and the program inherits the ignored disposition, as it would if started directly;
   - starts the program with `spawn`, with an empty signal mask, and waits for it with `wait`, retrying when the wait is interrupted. A child inherits its parent's mask, and the Rust standard library's `Command` passes it on unchanged on both of its ways of starting a process, so `typhoon run` clears it explicitly: in the child, after `fork` and before `exec`, it calls `pthread_sigmask(SIG_SETMASK, ...)` with the empty set, which is async-signal-safe (in Rust, a `pre_exec` hook), or it sets the equivalent attribute of `posix_spawn` (`posix_spawnattr_setsigmask` with `POSIX_SPAWN_SETSIGMASK`). If clearing the mask fails, the program never runs: the failure reaches `typhoon run` as a failure to start the program, which it reports as it reports any other. Its own mask stays as it inherited it: if `SIGINT` is blocked there, Ctrl-C stays pending in `typhoon run` and cannot end it, while the program, which starts with nothing blocked, receives it. A program's response to Ctrl-C therefore does not depend on the mask `typhoon run` was started with;
   - restores its previous `SIGINT` disposition when the program has ended, and also when starting it fails;
   - exits with the program's status, or with 128 + n when the program ended by signal n (§4.3 #5).

   Ctrl-C then ends a program that does not catch it with status 130, lets a program that calls `catch_shutdown` decide, and ends such a program at the second press, again with 130. Compilation itself can still be interrupted as before. `typhoon run` does not forward `SIGTERM`; a service receives `SIGTERM` directly when it runs as a built binary, as it does in a container.
9. **Not included**: Other signals, which keep their default actions; handlers written in Typhoon, which would need function values; clearing the flag; and a general `signal.catch(n)`, which would need signal constants (§6.8).

### 4.6 `std.env.get`

1. **Result**: The value of the environment variable `name`, or `None` when it is not set. A variable that is set to the empty string returns `""`. Each call returns a new `str`.
2. **Names**: Compared byte for byte, so case matters. A name that is empty or contains `=` or a NUL byte cannot name a variable, so the runtime returns `None` without asking the host.
3. **Values that are not UTF-8**: Invalid bytes are replaced with U+FFFD, one per maximal invalid subsequence, the rule `RFC-0006` §4.2 #3 applies to arguments, through `RFC-0006` §4.6 #1's single string constructor. `get` therefore never fails (§6.6). The requirement is on the resulting `str`, not on the path the bytes take: natively and in the harness the runtime receives the raw bytes and replaces them itself, while under Node.js `process.env` has already decoded every value into a JavaScript string, which the loader passes on as UTF-8. Node.js's decoding must give the same result for every malformed sequence (§7, to verify); a byte-order mark and an empty value pass through unchanged on every host.
4. **When it reads**: At each call. Typhoon code cannot change the environment; C code called through the FFI can (`setenv`), and later calls then see the change.
5. **Not included**: `set`, `remove`, and a listing of all variables (§6.6, §4.19).
6. **Sources**: Natively, the process environment. Under Node.js, `process.env`, of which only the object's own properties count, so a name such as `toString` is not found through the object's prototype; in the playground, an empty environment, so `get` always returns `None`; in the golden harness, only the variables of `# env:` directives (§4.13 #5, §4.15 #1).

### 4.7 `std.time`

1. **`time_ns() -> int`**: The wall-clock time in nanoseconds since 1970-01-01 00:00:00 UTC, not counting leap seconds (POSIX `CLOCK_REALTIME`). It follows changes to the system clock, so it can jump forward or backward between two calls. A time before 1970 is negative. An `int` holds it until the year 2262.
2. **`time() -> float`**: The same clock in seconds: the reading in nanoseconds, rounded to the nearest `float` and then divided by 10^9 with rounding to nearest. Both backends perform this conversion in the same runtime code, so the same reading gives the same `float`. Its precision is about a quarter of a microsecond for current dates.
3. **`monotonic_ns() -> int` and `monotonic() -> float`**: Nanoseconds and seconds, converted as in #2, from an unspecified starting point. Readings never decrease during a run and do not follow changes to the system clock. Only the difference between two readings in the same run is meaningful. Whether the clock advances while the machine is suspended depends on the platform. Both functions read the same clock, and both steps of the conversion are monotone, so for three successive calls `a = monotonic_ns()`, `b = monotonic()`, `c = monotonic_ns()`, the relation `float(a) / 1000000000.0 <= b <= float(c) / 1000000000.0` always holds. The wall clock has no such guarantee, because it may be set between two calls.
4. **Resolution**: Host-dependent. Natively it is that of `clock_gettime`, normally one nanosecond. Under Node.js the wall clock has millisecond resolution; browsers coarsen both clocks further, especially on pages without cross-origin isolation, such as the playground's. A program must not assume that two readings differ. How each host produces its readings is specified in §4.13 #1.
5. **Cost**: Natively, a reading calls `clock_gettime`, which on Linux and macOS normally reads the clock without a system call, and allocates nothing. On wasm, a reading is one host call.
6. **No `sleep`**: Both planned uses wait in `poll` with a timeout, which the network RFC provides, and the playground's worker cannot block synchronously without cross-origin isolation (§6.7).
7. **No calendar**: Dates and their formatting, such as an HTTP `Date` header, are left to library code written in Typhoon, computed from `time_ns()`.

### 4.8 Writing files

1. **`write_text(path, text)` and `write_bytes(path, data)`**: Write the UTF-8 bytes of `text`, or the bytes of `data`, to the file at `path`, and close it. They return `Ok(None)` or `Err(e)` with an `IoError`.
2. **Creating and truncating**: A file that does not exist is created; an existing file is truncated before it is written. The directory that would contain the file must exist; it is never created (§3.4). A new file gets the permissions `0o666` masked by the process's umask, the default of the C library, Node.js, and Rust; an existing file keeps its permissions. Symbolic links are followed, so writing through a link writes its target.
3. **Not atomic, not durable**: When writing fails partway—for example because the disk is full—the call returns `Err`, and the file may hold part of the data or nothing. Another process may observe the file while it is incomplete. `Ok` means that the operating system has accepted every byte, not that the bytes are on disk; nothing calls `fsync`. Atomic replacement and appending are not part of this RFC (§6.10, §4.19).
4. **Paths**: As `RFC-0006` §4.4 #1 specifies: the UTF-8 bytes of `path`, relative to the working directory, without expansion. A path that is empty or contains a NUL byte gives `not found` without asking the host, on every host, the playground included, as `RFC-0009` §4.9 #3 orders the checks. The empty path is new to this check: the operating system and Node.js already report it as not found, but a host that resolves paths against a directory, as the test harness does, would otherwise reach the directory itself. The check applies to every function of `std.fs`, the reading functions of `RFC-0006` and `RFC-0009` included, whose native results it does not change.
5. **Errors**: Messages use the verb `write` (§4.11), with `RFC-0006` §4.5 #4's reasons: `not found` when the directory does not exist or a path component is not a directory (`ENOENT`, `ENOTDIR`); `permission denied` (`EACCES`, `EPERM`); `is a directory` when `path` names a directory (`EISDIR`); `not supported on this host` in the playground; and `other error` for everything else, including a full disk, a read-only file system, an exceeded quota, a file larger than the process may write (`EFBIG`), and a closed pipe (§4.4 #3). The verb does not say which step failed.
6. **Every step is checked**: Opening, every write, and closing are each checked, and the first error is the one reported: an error from opening ends the call; after an error from writing, the file is still closed, and an error from that close is ignored; with no earlier error, an error from closing is reported. Every host follows this order, so none may rely on a facility that ignores errors from closing, such as dropping a Rust `File` (as `std::fs::write` does), or on a helper whose order of errors is not specified, such as Node.js's `writeFileSync` (§4.13 #5–#8).
7. **File-size limits**: Writing past the process's file-size limit (`RLIMIT_FSIZE`) raises `SIGXFSZ` natively. The runtime leaves that signal's disposition as the process inherited it. With the default action the process ends by the signal; if the signal is ignored, the write fails with `EFBIG` and the call returns `other error`, which the program may handle before it ends in any way. Either way the run has reached the file-size limit, a resource limit that this RFC adds to `RFC-0006` §4.11's memory and stack (§4.14 #8), so it is outside the two-backend comparison.
8. **Native implementation**: The file is opened with `O_WRONLY | O_CREAT | O_TRUNC | O_CLOEXEC` and mode `0o666`. The runtime writes directly from the `str` or `bytes` data without copying it, continues after partial writes, retries `EINTR`, and closes the file with an explicit `close` whose result it checks (#6).

### 4.9 Listing directories and querying file types

1. **`list_dir(path)`**: The names of the entries of the directory `path`: every entry, including names that begin with `.`, except `.` and `..`. Names carry no path prefix; a symbolic link is listed under its own name and not followed. The names are sorted in ascending order of code points, which is the byte order of their UTF-8 encodings and the order in which `sorted` arranges a `list<str>`, so the result does not depend on the order in which the file system or the host returns entries. Each call returns a new list. Entries created or removed while the call runs may or may not appear.
2. **Names that are not UTF-8**: If any name is not valid UTF-8, the whole call returns `Err` with the reason `invalid UTF-8` (§6.11). Skipping such a name would hide a file, and replacing its bytes would produce a name that cannot be opened.
3. **Errors**: Messages use the verb `list` (§4.11): `not found` (`ENOENT`, and `ENOTDIR`, including when `path` names a file; `RFC-0006` §4.5 #4 maps `ENOTDIR` to `not found`, and existing mappings do not change, §5 #7), `permission denied`, `not supported on this host` in the playground, `other error`, and `invalid UTF-8` from the runtime. A path that is empty or contains a NUL byte gives `not found` without asking the host (§4.8 #4).
4. **`exists(path)`, `is_file(path)`, and `is_dir(path)`**: `True` when `path` names an existing entry, a regular file, or a directory, respectively, following symbolic links, so a link whose target is missing does not exist. Any error—a missing entry, a directory on the way that cannot be searched, an empty path or a NUL byte (§4.8 #4), a host without a file system—gives `False`; the functions never fail. A FIFO, socket, or device exists but is neither a file nor a directory.
5. **Checks become outdated**: The answer describes the file system at the moment of the call. A program that is about to read a file reads it and handles the `Err`, rather than checking first. Nor is `is_file` a security check: a server that serves files from a root directory still has to validate request paths, for example against `..` components and symbolic links, before it opens them.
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
2. **Resolving the callee**: A call `f(...)` whose callee is a bare name follows `RFC-0005` §4.3 #3 completely: a local, then every kind of item in the current module's namespace—declared or imported functions, generic or not, structs, constants, and module aliases—and only then a built-in. Today a module alias used as a callee, as `len` in `len(x)` after `import std.io as len`, is already rejected with ``module `len` is not a value`` before calls are checked, but call checking consults locals, structs, and functions before the built-ins and not constants, so a constant named after a built-in falls through to the built-in. The implementation of this RFC, or of `RFC-0009` if it lands first (its `ord` and `chr` need the same order), adds constants, declared or imported, so that §4.16 #1's diagnostics hold for `eprint`, `ord`, `chr`, and every other built-in. *(Update: Landed with `RFC-0009` in [#88](https://github.com/Kilerd/typhoon/pull/88): constants now shadow all built-ins in call and `for ... in range(...)` positions, reporting ``cannot call a value of type `...` `` with label `` `name` is a constant``.)* This fixes a deviation from `RFC-0005` that some existing programs rely on; §4.16 #6 lists what changes for them. Whether a call is `process.exit` depends on the item it resolves to, through a module alias or an item import: `import std.process.exit as quit` makes `quit(3)` the diverging statement, and `import std.process.exit as panic` makes `panic(3)` exit with status 3, because the imported item hides the built-in `panic`, which today's check for a shadowed `panic` must therefore also recognize.
3. **Runtime entry points** (`crates/runtime`; lengths are `i64`, and every other argument and result is a pointer unless stated otherwise):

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
| `ty_rt_exit_reason` | `() -> i32` | Wasm only, called by hosts rather than by programs: why the program ended, recorded before `host_exit` is called: 0 for a return from `main`, 1 for `process.exit`, 2 for an `Err` from `main`, 3 for a panic (§4.13 #5). |

   Fallible calls follow `RFC-0006` §4.8 #2: the payload goes to `*out`, and the result is null or the `IoError`. `ty_fs_write` has no payload and therefore no `out` slot. A `bytes | str` argument is passed as a data pointer and a length (`RFC-0009` §4.4 #3), and `write_text` and `write_bytes` share `ty_fs_write` in the same way. Recording the exit reason stores one integer and allocates nothing, so a panic caused by exhausted memory still reports it.
4. **Lowering of `eprint`**: First the argument expressions, from left to right, into temporaries, exactly as `print` evaluates them today; then `ty_eprint_begin()`; then the `ty_print_*` calls, separators, and `repr` captures that `print` emits for the same values; then `ty_eprint_end()`. No argument expression runs between `ty_eprint_begin` and `ty_eprint_end`, so output that an argument prints is never captured, and a `?` in an argument returns before the buffer exists (§4.2 #2). Between the two calls, the runtime directs printing into the buffer, as `repr` does with `ty_repr_begin` and `ty_repr_end`, including the suspension of the buffer while a `__repr__` runs (`docs/DESIGN.md` §3.11).
5. **Lowering of `process.exit`**: A call of `ty_process_exit`, followed by `unreachable`, as after `ty_panic`.

### 4.13 WebAssembly host interface

1. **New imports**: The runtime module, `typhoon_rt.wasm`, imports six more functions from `env`, for 14 in all. As `RFC-0006` §4.9 #2 requires, it imports every one of them whether or not a program uses it, and every host provides them; user modules import nothing new.

| Import | Signature | Contract |
|---|---|---|
| `host_env_get` | `(ptr: i32, len: i32) -> i32` | Looks up the variable whose name is the UTF-8 bytes at `ptr`. Returns the byte length of its value and holds the value as the pending result (#2), `-1` when the variable is not set, or `-6` when the value is too long (#2); the runtime treats any other negative result as not set. |
| `host_clock` | `(clock: i32) -> i64` | The reading of clock 0 (wall clock, nanoseconds since 1970) or clock 1 (monotonic, nanoseconds). |
| `host_write_file` | `(path_ptr: i32, path_len: i32, data_ptr: i32, data_len: i32) -> i32` | Creates or truncates the file, writes the data, and closes it (§4.8). Returns `0` or a negative error code. |
| `host_list_dir` | `(ptr: i32, len: i32) -> i32` | Reads the directory and holds its entry names, each followed by a NUL byte and in any order, as the pending result. Returns the result's byte length, `-6` when the result is too long (#2), or a negative error code. |
| `host_stat` | `(ptr: i32, len: i32) -> i32` | Following symbolic links: `1` for a regular file, `2` for a directory, `3` for anything else, or a negative error code. |
| `host_take` | `(ptr: i32)` | Copies the pending result to memory at `ptr` and discards it. |

   The error codes are `RFC-0006` §4.9 #1's: `-1` not found, `-2` permission denied, `-3` is a directory, `-4` not supported on this host, and `-5` other error; any other negative value is treated as `-5`, except from `host_env_get`, whose row says how its results are read. `-6` is not an error code: only `host_env_get` and `host_list_dir` return it, for a result too long to report (#2).
   - **Addresses and lengths**: Every pointer and length passed to a host import, those of `RFC-0006` included, is an unsigned 32-bit value, although wasm's `i32` type and JavaScript's numbers would read one at or above 2^31 as negative. Hosts convert them as unsigned (`ptr >>> 0` in JavaScript, `ptr as u32 as usize` in Rust) and check that `ptr + len` does not exceed the memory's size, computing the sum without overflow. A failed check is a bug in the runtime, and the host traps.
   - **Clock readings**: `host_clock` returns a signed 64-bit count of nanoseconds, which JavaScript receives and returns as a `BigInt`. Hosts compute it without passing through a JavaScript number larger than 2^53: under Node.js the wall clock is `BigInt(Date.now()) * 1000000n`, converted before the multiplication, and the monotonic clock is `process.hrtime.bigint()`; in a browser the monotonic clock is `BigInt(Math.floor(performance.now() * 1000000))`. The `wasmtime` harness converts Rust's `SystemTime`, negative before 1970, and an `Instant` taken when the host starts.
2. **Pending results**: A call that returns a length of zero or more leaves its result with the host, and the runtime then always calls `host_take`, also for a length of zero, so the result is consumed and at most one is pending at any time. A result longer than 2^31 − 1 bytes cannot be reported as an `i32` length, and it could not be used either: the runtime would need room for the copy and for the values made from it, a `str` of at least as many bytes or one `str` per name, together more than the 4 GiB that a wasm32 memory can hold. Such a run reaches the memory limit of §4.14 #8, and it ends like one: the host keeps nothing and returns `-6`, and the runtime ends the program as it does when an allocation fails, with `panic: out of memory` and status 101, never with an `IoError` or `None`. The native backend has no such bound: it returns the value or the listing while memory lasts. Calling `host_take` with no result pending is a bug in the runtime, and the host traps. The bytes that reach the runtime are those the host has: in the `wasmtime` harness the raw bytes of names and values, which the runtime checks as §4.6 #3 and §4.9 #2 specify; under Node.js, `readdirSync` with `encoding: "buffer"` gives raw names, while environment values arrive already decoded (§4.6 #3).
3. **Output**: Standard output and standard error keep using `host_write` (fd 1 and 2).
4. **Behavior on each host**:

| Function | Node.js (the generated `<stem>.js`) | `wasmtime` harness | Playground |
|---|---|---|---|
| `eprint`, `io.write`, `io.write_err`, `io.flush` | Raw bytes to descriptors 1 and 2 (#6) | Captured as bytes | Shown in one pane, in order; bytes that are not UTF-8 are shown as U+FFFD (#7) |
| `process.exit` | The process's exit status | The recorded status | Shown with the status (#7) |
| `io.read_stdin_bytes` | Standard input | `# stdin:` and `# stdin-file:` bytes | The standard-input box |
| `env.get` | `process.env` | `# env:` variables only | Always `None` |
| `time.*` | `Date.now()` for the wall clock, `process.hrtime.bigint()` for the monotonic clock | The harness machine's clocks | `Date.now()` and `performance.now()`, coarsened |
| `fs.write_text`, `fs.write_bytes`, `fs.list_dir` | `node:fs` | `std::fs`, inside the run directory (#8) | `Err`: `not supported on this host` |
| `fs.exists`, `fs.is_file`, `fs.is_dir` | `node:fs` | `std::fs`, inside the run directory (#8) | `False` |
| `std.signal` | Rejected at compile time (§4.5 #6) | Rejected at compile time | Rejected at compile time |

5. **The loader** (`crates/driver/assets/loader.js`): `runTyphoon(options)` gains:
   - `env`: an object mapping names to string values (default: empty). Only its own properties are looked up (§4.6 #6).
   - `writeFile(path, bytes)`, `listDir(path)`, which returns an array of `Uint8Array` names, and `stat(path)`, which returns `"file"`, `"dir"`, or `"other"`. Each throws an error with a Node.js-style `code` on failure, mapped as `readFile`'s errors are (`RFC-0006` §4.9 #3). When an option is absent, the corresponding import returns `-4`.
   - `stdoutBytes(bytes)` and `stderrBytes(bytes)`: callbacks that receive raw output bytes, each call with the bytes of one `host_write`, in the order the program wrote them. When one is given, it replaces the text callback `stdout` or `stderr` for that stream. A callback returns nothing: it returns once it has delivered every byte or given up on the rest, so it applies §4.2 #9 itself, partial writes and waiting included, and the loader never sees a written length. A callback reports a closed reader by throwing an error whose `code` is `"EPIPE"`: the loader then ends the program as `host_exit(141)` would, so the result is status 141 with `exitReason` `"pipe"`, and not a trap. Any other error that a callback throws is a failed write, which the loader ignores, as §4.2 #9 requires. The loader itself never ends the embedding process; the embedder decides what to do with the result.
   - The result gains `exitReason`: `"return"`, `"exit"`, `"error"`, or `"panic"`, read from the runtime's `ty_rt_exit_reason` export after `host_exit` (§4.12 #3), beside `exitCode` and `trapped`; it is `"pipe"` for a closed standard stream and `"trap"` for a trap. The `wasmtime` harness reads the same export. *(Amended: if the runtime does not export `ty_rt_exit_reason` or returns a code outside `0..=3`, both hosts report `"unknown"` instead of `"exit"`.)*
6. **The generated `<stem>.js`**:
   - It passes `process.env`; a `writeFile` built from `fs.openSync`, a loop of `fs.writeSync`, and `fs.closeSync`, which reports errors in the order of §4.8 #6; `(p) => fs.readdirSync(p, { encoding: "buffer" })`, which yields names that are not UTF-8 unchanged; and a `stat` built on `fs.statSync`.
   - It writes output through `stdoutBytes` and `stderrBytes`. Today the loader decodes output into text and the `<stem>.js` encodes it again, which would turn the byte `0xFF` from `io.write` into the three bytes of U+FFFD and break the two-backend rule. Each callback applies §4.2 #9 with `fs.writeSync`: it calls `fs.writeSync` until every byte is written, because a call may write fewer bytes than it is given; it retries at once on `EINTR`; on `EAGAIN` it sleeps for a short interval with `Atomics.wait`, Node.js's only synchronous sleep, and retries; it rethrows `EPIPE`, so that the loader ends the program with status 141, the status a shell reports for the native binary (§4.4 #2); and on any other error, or a call that writes nothing, it drops the rest of the bytes and returns.
   - It sets `process.exitCode` from the result and returns, so Node.js exits once its output is written.
7. **The playground** (`web/worker.js`): It passes no file-system options, so it behaves as the table of #4 states.
   - **Decoding**: It receives raw bytes through `stdoutBytes` and `stderrBytes` and decodes each stream with its own streaming decoder, created with `ignoreBOM: true` (`RFC-0006` §4.9 #3). When the program switches from one stream to the other, the decoder of the stream it leaves is ended, so an incomplete UTF-8 sequence there becomes one U+FFFD in its place; when the program ends, both decoders are ended in the same way, so output that stops inside a character shows one U+FFFD. The pane shows the decoded pieces in the order they were written, each labeled by its stream. That is not always the decoding of the merged bytes: stdout `c3` followed by stderr `a9` shows `��`, where the merged bytes `c3 a9` would decode to `é`, because a character is never assembled from bytes of two streams. A character split across consecutive writes to one stream, with no write to the other between them, is joined as before. The pane is a display: the program writes the same bytes in the playground as under any other host, and the two-backend rule concerns those bytes, not what the pane shows (§4.14 #1).
   - **Labels**: It labels a run `panic` or `error` from `exitReason` (#5), and `trap` from `trapped`, never from the status or the text on standard error. Today it labels every status 101 and 1, which a program can now choose with `process.exit`.
   - `eprint` joins `TYPHOON_BUILTINS` in `web/main.js`.
8. **The `wasmtime` harness** (`crates/driver/tests/common/wasm.rs`): `Host` gains the `# env:` variables, the machine's clocks (#1), and file writing, directory listing, and `stat` resolved against the run's temporary directory (§4.15 #3). Writing follows §4.8 #6 with an explicit, checked close. Every path that reaches the new imports meets `RFC-0006` §4.12 #4's constraint for reading: an absolute path, or one that leaves the run's directory through `..`, even on the way, fails the test, while a `..` that stays inside it, as in `sub/../a.txt`, is allowed; the empty path never reaches the host (§4.8 #4). Pointers and lengths are converted as unsigned (#1).
9. **Still not WASI**: `RFC-0006` §6.9 asked to reconsider WASI preview 1 when writing files and environment variables arrive. §6.12 does so and keeps the custom imports.

### 4.14 The two-backend rule

1. **Inputs and outputs**: `RFC-0006` §4.11's rule becomes:

   > **A program that both backends compile produces, when run with the same inputs and without reaching a resource limit (#8) on either backend, byte-identical standard output, the same exit code, byte-identical standard error, and byte-identical contents of the files it writes, on both backends; when standard output and standard error refer to the same file or pipe, the merged bytes are identical too.** Its inputs are its arguments, the bytes of its standard input, the state of the file system that it observes through `std.fs` at the same paths relative to its working directory, the values of the environment variables it reads, and the clock readings it receives.

2. **Clocks**: Nothing guarantees that two runs receive the same clock readings, nor that they receive different ones: two runs on a host with a coarse clock may well read the same values. A program that prints a time stamp therefore cannot be compared byte for byte, while the rule still requires the same output for the same readings. Production hosts—the native runtime, the generated `<stem>.js`, and the playground—always read the machine's clocks (§4.13 #1), and neither the runtime nor they have a hook that replaces them (§6.7). Golden cases therefore assert relations between readings instead of values (§4.15 #6). Fixed readings exist only in a test host: the `wasmtime` host of one driver test returns them to check the conversion of §4.7 #2 (§4.20 #3).
3. **Environment**: Natively and under Node.js, the program reads the process environment; the harness gives both backends the same `# env:` variables. The playground's empty environment is a different input, not a difference between backends.
4. **Signals**: Programs that use `std.signal` are native-only, and `RFC-0007` §4.10 #6 excludes them from the comparison.
5. **Standard streams that are also files**: Standard output or standard error may be a file that the program also reads, writes, lists, or queries through `std.fs`. On wasm, output reaches the host at the end of every call that writes it; natively, the flushes before writes to standard error (§4.2 #4) and before every `std.fs` operation (§4.2 #8) put every byte written before such an operation into the file first. Both backends therefore make the same sequence of writes to such a file, and the rule of #1 holds for it. Without §4.2 #8, `io.write("A")` followed by `fs.write_text("out", "B")` with standard output redirected to `out` would leave `B` under Node.js and `A` natively, where the `A` would reach the file only at exit.
6. **Standard streams that fail**: A run in which a write to standard output or standard error meets a closed pipe or fails is outside the rule, because when each write happens, and so how much output one failure loses, depends on flush timing, the second permitted difference.
   - **A reader that goes away**: This includes a pipe whose reader closed it before the program started. One backend may end with status 141 at a point where the other has not yet written and goes on: after `io.write("A")`, a program that then computes without end is ended under Node.js by the write of `A`, while natively `A` stays in the buffer and the program keeps running. Two things hold on both backends all the same. A write that meets the closed pipe ends the program with status 141 (§4.4 #2, §4.13 #6). And because of the flushes of §4.2 #4 and #8, a program that has written anything to a closed standard output ends before its next write to standard error and before its next operation of `std.fs`. The driver tests of §4.20 #2 check these two properties, not that the runs are equal.
   - **Other failed writes**: A write that fails for another reason, such as a full disk behind a redirection, loses the rest of its request (§4.2 #9), and requests are divided differently on each backend.

   The harness, which captures output in memory, never produces either case.
7. **Permitted differences**: Exactly the two of `RFC-0006` §4.11. The first, missing host capabilities, now also covers `write_text`, `write_bytes`, and `list_dir`, which return `not supported on this host` in the playground, and `exists`, `is_file`, and `is_dir`, which return `False` there. The second, flush timing, covers the native flush points of §4.2 #6: they decide when output becomes visible, never which bytes are written or in what order, including the merged order of the two streams. A standard stream in non-blocking mode is not a further difference: both backends wait for it under §4.2 #9, so a full pipe delays output on both and drops it on neither.
8. **Resource limits**: `RFC-0006` §4.11 names two resource limits, memory and stack. This RFC adds a third and assigns one new case to the first:
   - **The file-size limit**: A run reaches it when a write would make a file larger than the process's file-size limit (`RLIMIT_FSIZE`), which the process inherits from whoever started it: a write through `std.fs`, or a write to a standard stream that is redirected to a file. Natively, with `SIGXFSZ` at its default action, the process ends by that signal, with status 153 on Linux and macOS as a shell reports it; where the signal is ignored, the write fails with `EFBIG`, so a call of `std.fs` returns `other error` (§4.8 #7) and a write to a standard stream is a failed write (§4.2 #9). Node.js ignores the signal, so under Node.js such a write fails with `EFBIG` while the native binary may end by the signal (§7, to verify). Unlike the other limits, this one has no ending of its own: where the signal is ignored, the program receives an ordinary `Err` with `other error`, which has other causes too, and it may handle that and end with status 0 or any status it chooses. A run is outside the rule exactly when one of its writes in fact exceeded the limit, whatever its ending. The golden harness sets no file-size limit of its own, and its runs inherit the limit of the process that runs the tests, which may be finite. Before it runs any case, it therefore raises its soft limit to the hard limit and fails, naming the limit, unless the result is unlimited, so no golden run can reach the limit, and `# wasm: skip` reasons keep naming only memory and stack (`RFC-0006` §4.12 #8).
   - **Results too long for a wasm memory**: An environment value or a directory listing longer than 2^31 − 1 bytes ends a wasm run with `panic: out of memory` (§4.13 #2), the ending of the memory limit.

   How a run ends never puts it outside the rule by itself (§4.3 #4); reaching a limit does, as do the failing standard streams of #6. A panic with a message other than `out of memory` and a status chosen with `process.exit` are ordinary endings: the rule covers such a run unless it in fact reached a limit, as a program has that handles the `Err` of the file-size limit and then calls `process.exit`. A closed standard stream is outside the rule only for the reason of #6, and a second shutdown signal occurs only in programs that use `std.signal`, which are native-only (#4).

### 4.15 Golden harness

1. **`# env: NAME=value`**: Sets one environment variable for the run. The text after the `:` follows `RFC-0006` §4.12 #1's rules for values: one space after the `:`, and the rest of the line kept verbatim. `NAME` is the text before the first `=`; the value may be empty and may contain `=`. The directive may repeat, but each `NAME` at most once. The layout check reports a missing `=`, an empty `NAME`, a repeated `NAME`, a NUL byte in the name or the value (which no process environment can hold, so the native run could not start while the wasm host would accept it), and the directive in `tests/fail`.
2. **A cleared environment**: Native runs start the binary with an empty environment plus the `# env:` variables, and the `wasmtime` host provides exactly those variables. No case can depend on the environment of the machine that runs the tests.
3. **A temporary working directory**: Every run, native or wasm, uses its own new temporary directory, which is removed afterwards. For a directory case, it holds a copy of every file in the case's directory, `.ty` sources included; for a single-file case, it is empty, as `RFC-0006` §4.12 #2 requires. Build outputs are never placed in it. `# stdin-file:` still names a file in the case's directory.
4. **What isolation covers**: The copy keeps a case from changing the checkout through relative paths inside its directory, and keeps the two backends from seeing each other's files. It is not a sandbox: a native run can still reach other files through an absolute path, a path that leaves the directory through `..`, or a symbolic link. One rule holds for every case: a program may use only relative paths that never leave its directory, not even on the way through a `..`, as `RFC-0006` §4.12 #4 requires. The layout check rejects symbolic links in case directories, so the copy holds regular files and directories only. The `wasmtime` host fails a wasm run whose program breaks the rule (§4.13 #8), but that check cannot protect the native run: the two runs are separate, a native write outside the directory has happened by the time a wasm run could fail, and a program that chooses a path from its inputs, such as a clock reading, need not take the same branch in both runs. Reviewers therefore check every case that uses `std.fs` against the rule, whether or not it also runs on `wasmtime`.
5. **Written files**: A case checks what it wrote by reading it back and printing it; there is no directive for expected files.
6. **Time**: Golden cases assert only relations that the language guarantees whatever the clocks do: the relation of §4.7 #3 between successive monotonic readings, monotonic readings never decreasing over a loop, and the types of all four results. Nothing about the wall clock's value is guaranteed, since it may be set at any time. The conversion of §4.7 #2 is tested exactly by runtime unit tests and by a driver test under a `wasmtime` host whose clocks return fixed readings (§4.20 #3).
7. **Signals**: `tests/run` cases that use `std.signal` carry `# wasm: error only available on the native target` and run natively without receiving a signal. Delivery is tested by driver tests (§4.20 #2).
8. **Expected text, compared as bytes**: As `RFC-0006` §4.12 #1 requires, the expected standard output is the UTF-8 encoding of the `# expect:` lines, each followed by a newline, and the expected standard error that of the `# stderr-exact:` lines; each is compared with the raw bytes that each backend wrote, never with a decoding of them. A program that writes the byte `ff` where a case expects U+FFFD, whose encoding is `ef bf bd`, therefore fails. Output is decoded, with U+FFFD for invalid bytes, only to show a failure. Directive lines are UTF-8 text, and each stands for a whole line, so the directives cannot express output that is not valid UTF-8 or that lacks a final newline, nor require standard error to be empty. Such cases are driver tests that compare raw bytes and the status, natively and under `wasmtime` (§4.20 #3).
9. **Milestones**: As `RFC-0008` §4.11 and `RFC-0009` §4.15 require, an implementation PR tags every case it adds with the milestone that `CURRENT_MILESTONE` in `crates/driver/tests/golden.rs` names when the PR lands, or raises `CURRENT_MILESTONE` in the same PR to the milestone its cases carry, so that no case is reported as ignored. Tagging the cases `H1`, this RFC's roadmap milestone, would skip all of them, because CI does not set the `TYPHOON_MILESTONE` override. A successful `cargo test` does not by itself show that nothing was ignored, so the implementation PR adds a CI step that fails unless the golden summary reports `0 ignored`.

### 4.16 New names, existing programs, and migration diagnostics

1. **`eprint`**: A new built-in function. In value position a name resolves to a local, then to the module namespace, then to a built-in (`RFC-0005` §4.3 #3), so a local or any item named `eprint` in a module's namespace hides the built-in there, with the call resolution of §4.12 #2. A declared or imported function, generic or not, is called instead; a local makes `eprint(...)` report the existing ``cannot call a value of type `int` `` labeled ``` `eprint` is a variable```, and a declared or imported constant the same diagnostic labeled ``` `eprint` is a constant```; and a module alias reports the existing ``module `eprint` is not a value``. None of them falls back to the built-in, as for `RFC-0009` §4.6 #4's `ord` and `chr`. A program that called `eprint` without declaring it did not compile before, so no valid program changes meaning.
2. **New items and modules**: Each new item previously reported ``module `std.io` has no item `write` `` (or the same for its module), and each new module ``cannot find module `std.time` ``. Standard paths never consult files (`RFC-0006` §4.1 #1), so user modules named `time.ty`, `process.ty`, or `signal.ty` are unaffected; one module cannot bind both a user module and a standard module under the same name without `as`.
3. **Runtime changes that every native program sees**: `SIGPIPE` is ignored, but a closed standard output or standard error still ends the program with status 141 (§4.4 #2), so `prog | head` behaves as before. Closed standard descriptors are reopened on `/dev/null` (§4.4 #5), so output to a closed stream is discarded as before, now without a failed system call, and the next file a program opens receives a higher descriptor number, which a listing of `/proc/self/fd` would show. Standard output is flushed before file operations (§4.2 #8), which changes only when output appears, and every write to standard output and standard error follows §4.2 #9, so a stream in non-blocking mode delays output instead of dropping it. Programs that call C see the difference of §4.4 #3, and no such program exists yet, because `RFC-0007` is not implemented. `typhoon run` reports a death by signal as 128 + n instead of 1 (§4.3 #5).
4. **The harness**: Clearing the environment and running in a temporary copy change nothing for existing cases, which neither read the environment nor write files; fixture files are found in the copy as in the case directory.
5. **The corpus**: No `.ty` file in the repository declares or calls `eprint` or uses any item of this RFC, so no existing case changes.
6. **Calls that no longer reach a built-in**: The two kinds of name discussed in §4.12 #2 behave differently today:
   - **Constants** (the change): A call whose callee is a constant named after a built-in, declared or imported, falls through to the built-in today, so `const print: int = 1` followed by `print(2)` prints `2`. Under §4.12 #2 the call resolves to the constant and reports ``cannot call a value of type `int` `` labeled ``` `print` is a constant```. The fix affects only such calls, and only by turning them into errors: no call that compiled before resolves to a different item and still compiles. Such a program is migrated by renaming the constant, after which every call reaches the built-in as before. No `.ty` file in the repository contains such a call.
   - **Module aliases** (no change): A module alias named after a built-in, such as `import std.io as len` followed by `len(x)`, already reports ``module `len` is not a value``, and it keeps doing so.

### 4.17 Cost and the zero-diff invariant

1. **Zero diff**: A program that compiles both before and after this RFC, with every name resolved as before, compiles to byte-identical LLVM IR and a byte-identical user wasm module. The only programs whose resolution changes are those that call a constant named after a built-in (§4.16 #6), which no longer compile, so every program that still compiles is covered. Such a program cannot resolve a call to the built-in `eprint`, because such a call did not compile before (§4.16 #1), and it imports none of the new modules or items, which did not exist. For programs written after this RFC, importing a new module without using its items adds nothing to the output either, except that an import of `std.signal` alone already makes the wasm backend reject the program (§4.5 #6). Runtime declarations are emitted only for the functions a program uses; the wasm import order follows a fixed enumeration in which existing entries keep their relative order; and `_start` and the native entry point do no new work in generated code. Existing IR and WAT snapshots do not change.
2. **What does change**: The invariant covers generated code only. `libtyphoon_runtime.a` and `typhoon_rt.wasm` change, and so do the loader and the generated `<stem>.js` of every wasm package (§4.13 #5–#6). Every native program's run-time behavior changes in the ways of §4.16 #3. The costs below are estimates, which the implementation PR measures.
3. **Compile time**: Eighteen new items in the standard library table; no file is read and nothing is parsed. The budgets of `bench/compile_time.py` stay as they are.
4. **Start-up**: `ty_rt_init` adds one `sigaction` and three `fcntl` calls, on the order of a microsecond.
5. **Run time**: `eprint` costs its formatting plus one `write`, and one more when standard output has pending output: the order of Go's `fmt.Fprintln(os.Stderr, ...)`, which also writes standard error unbuffered. At the `H3` target of 3,000 requests per second, one log line per request is 3,000 system calls per second. Every `std.fs` operation, reading included, adds the flush check of §4.2 #8, one load and branch when no output is pending. A clock reading allocates nothing and normally makes no system call. `env.get` costs one lookup and one allocation. `list_dir` costs one allocation per name plus an O(n log n) sort. `write_text` and `write_bytes` copy nothing natively; on wasm the host copies the data once. Programs that use none of this run the same code as before, apart from start-up, so the Go-comparison benchmarks are unaffected.
6. **Size and the single binary**: The native runtime uses only C library functions it already links (`clock_gettime`, `getenv`, `opendir`, `sigaction`, and the like), so no dependency is added and the check of `bench/compile_time.py --check` is unaffected. Linking does not strip unused sections (`RFC-0006` §4.13 #2), so the new runtime code, including directory reading, sorting, and signal handling, may appear in every native binary; the implementation PR reports the sizes of `libtyphoon_runtime.a`, `typhoon_rt.wasm`, and a native hello-world binary before and after.

### 4.18 Relationship to other RFCs

1. **`RFC-0006`**: This RFC extends its table, its standard-input buffer, its error messages (with verbs, §4.11), its host interface, its two-backend rule (§4.14), and its harness (§4.15), and designs the items its §4.15 #1 and #5 left for later.
2. **`RFC-0007`**: `std.signal` uses its native-only mechanism (§4.5 #6–#7); `io.flush()` lowers to its flush export (§4.12 #3); flushing before writes to standard error and before `std.fs` operations adds flush points beside its flush before C calls, and keeps its statement that standard error is unbuffered (`RFC-0007` §4.8 #4). Ignoring `SIGPIPE` in every program goes beyond `RFC-0007` §4.9 #4, which expected a future network library to do so, and changes what C code sees (§4.4 #3).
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
- **`IoError`**: Reasons for conditions that are `other error` today—no space, a read-only file system, a file too large, a closed pipe—and `kind()` (`RFC-0006` §4.5 #6). Moving a code away from a reason it already maps to, such as giving `ENOTDIR` a reason of its own instead of `not found` (§4.9 #3), would change existing messages, so it is not additive and needs its own decision on compatibility.

### 4.20 Golden tests and verification

Every case is added by this RFC's implementation PR and runs in CI when it is added: natively, and for `tests/run` cases also on `wasmtime`, except the native-only cases of §4.15 #7, whose wasm pass checks the rejection. The golden summary in CI reports `0 ignored`. No case is a placeholder tagged with a later milestone.

1. **Golden cases** (expected text, compared with the raw output byte for byte, as §4.15 #8 describes):
   - **`tests/run`, output**: `eprint` with no arguments, one, and several, of every printable type, including containers and a struct with `@derive(Repr)`, asserted with `# stderr-exact:`; an `eprint` whose argument calls a function that prints, whose output appears on standard output; an `eprint` whose argument applies `?` to an `Err`, after which the caller's `print` output still reaches standard output, so no buffer was left behind; a struct whose `__repr__` prints and calls `eprint`; `print`, `eprint`, `io.write`, and `io.write_err` alternating, with `str` and `bytes` arguments, empty values, and complete lines; `io.flush()`; a user function named `eprint`, a generic one, and a directory case that imports a function as `eprint`, each called instead of the built-in.
   - **`tests/run`, exit**: `process.exit` with 0, 3, and 255, from `main` and from a nested function, inside a `main` that returns `Result` (no `error:` line), after `print` (the output appears), after `import std.process.exit as quit` and `import std.process.exit as panic`, and as the diverging branch that narrows `if r is Err { ... }`; codes -1 and 256, asserting `# exit: 101` and `# stderr-exact: panic: exit code must be in range(0, 256)`.
   - **`tests/run`, environment**: a variable from `# env:`, an unset one, an empty value, a value containing `=`, `toString`, and names that are empty or contain `=` or a NUL byte, all giving `None` where §4.6 #2 says.
   - **`tests/run`, time**: the relations of §4.15 #6.
   - **`tests/run`, files** (directory cases): `write_text` and `write_bytes` read back with `read_text` and `read_bytes`; a long write followed by a shorter one, which shows truncation; a missing parent directory (`not found`); a directory as the target (`is a directory`); the empty path and a path containing a NUL byte, for every function of `std.fs`; `list_dir(".")`, whose sorted result includes a hidden fixture, the case's `.ty` files, and the files the case wrote; `list_dir` of a file and of a missing path; `exists`, `is_file`, and `is_dir` on a file, a directory, a missing path, and `.`; and `?` in `main`, asserting `# stderr-exact: error: IoError("write ...")`.
   - **`tests/run`, standard input**: `read_stdin_bytes` alone, after `read_line`, twice in a row, and with a `# stdin-file:` fixture that is not UTF-8.
   - **`tests/run`, signals**: `catch_shutdown()` called twice and `shutdown_requested()` returning `False`, with `# wasm: error only available on the native target`; a directory case whose only call of a `std.signal` item is in another module's function that `main` never calls, which the wasm backend still rejects (`RFC-0007` §4.10 #1).
   - **`tests/fail`**: `process.exit(1)` used as a value; `io.write(1)`; `fs.write_bytes(p, "text")`; an unused `fs.write_text(...)`; a local named `time` after `import std.time`; a local, a constant, an imported constant (a directory case), and a module alias named `eprint`, each before a call of `eprint(...)`; `const print: int = 1` before `print(2)`, and `import std.io as len` before `len(x)`, which keeps today's diagnostic (§4.16 #6); `eprint(x=1)`; `import std.process.spawn`; and `import std.os`, whose note lists the six standard modules.
2. **Driver tests** (Unix). Every handshake has a timeout, and a failing test kills the program it started. A signal is sent only after the program has acknowledged the previous one, because the kernel may merge signals that are pending together (`signal(7)`).
   - **Shutdown**: a program that calls `catch_shutdown`, prints `ready`, calls `io.flush()`, and loops until `shutdown_requested()`, then prints `stopping`. The test reads `ready`, sends `SIGTERM`, and expects `stopping` and status 0; the same with `SIGINT`. A second program prints `ack` and flushes when it sees the flag, and then loops without checking it again; the test sends `SIGTERM`, reads `ack`, sends a second `SIGTERM`, and expects the program to end by the signal, with status 143.
   - **Inherited mask**: the shutdown programs also start with `SIGTERM` and `SIGINT` blocked in their initial signal mask, as a parent's mask is inherited across `exec`, and must behave exactly as above: status 0 after one signal, 143 after two (§4.5 #1). A third program prints `waiting`, flushes, and reads a line from standard input before it calls `catch_shutdown`, then loops until `shutdown_requested()` and prints `stopping`. Started with both signals blocked, it receives `SIGTERM` after `waiting`, while it waits for the line, and the signal stays pending; the test then writes the line and expects `stopping` and status 0, because unblocking delivers the pending signal as a first request.
   - **Process 1** (Linux): the shutdown programs and the closed-pipe programs below also run as process 1 of a new PID namespace (`unshare --pid --fork`, through `sudo` where the runner requires it), expecting status 0 after one signal, 143 after two, and 141 for a closed pipe (§4.4 #7). The test sends each signal to the namespace's process 1 itself, the program, whose process ID in the test's namespace it finds as the child of `unshare`, never to `unshare` or `sudo`, which do not forward signals to it; and it sends them with the privileges it started the program with, through `sudo kill` when it used `sudo`. The test is skipped only when the namespace cannot be created, and CI sets a variable that turns that skip into a failure. The container test of milestone `H3` repeats the second signal and the closed pipe inside the real image.
   - **Closed pipes**: standard output, or standard error, connected to a pipe whose read end is closed before the program starts. Programs end through each path of §4.4 #2: a buffered `print` followed by the end of `main`; a `print` followed by `process.exit(0)`; `io.write` followed by `io.flush()` and then an `eprint` that must not appear; an `eprint` to the closed standard error; and a `print` followed by `fs.write_text`, after which the file must not exist (§4.14 #6). Each expects status 141 and nothing on standard error, natively and under Node.js.
   - **Standard descriptors** (Linux): the program starts with descriptors 0 and 1 closed and descriptor 2 a pipe, calls `catch_shutdown()`, which opens the runtime's internal pipe, writes `ready` with `eprint`, and waits for the flag. The test checks that `/proc/<pid>/fd/0` and `/proc/<pid>/fd/1` refer to `/dev/null`, so the internal pipe received higher descriptors, and then sends `SIGTERM`.
   - **Flush**: a program that calls `catch_shutdown()`, writes a prompt with `io.write`, calls `io.flush()`, and then loops until `shutdown_requested()`, a wait without any other flush point. The test reads the prompt before it sends `SIGTERM`, and then expects status 0; without the flush, reading the prompt would time out.
   - **Full pipes**: standard output, or standard error, connected to a pipe in non-blocking mode that the test has filled to capacity, with its read end kept open. The program writes `x` with `io.write` and `io.flush()`, or with `io.write_err`, then prints `done` to the other stream. The test checks that the program has not ended after a short wait, then drains the pipe, and expects the bytes it filled the pipe with followed by `x`, `done` on the other stream, and status 0, natively and under Node.js (§4.2 #9). In a second run the test closes the read end instead of draining it while the program waits, and expects status 141 within the handshake's timeout, so a wait that saw only `POLLERR` retried the write.
   - **A standard stream that is also a file**: with standard output redirected to `out.txt`, `io.write("A")` followed by `fs.write_text("out.txt", "B")` leaves `B`, and `print("A")` followed by `fs.read_text("out.txt")` reads `A` and a newline, natively and under Node.js (§4.14 #5).
   - **`typhoon run`**: `SIGINT` sent to the process group of `typhoon run` running a program that does not catch it gives status 130; running a program that catches it, the program's status; and a second `SIGINT` after the program's acknowledgment, 130 again. The first case also passes when `typhoon run` itself starts with `SIGINT` blocked, which shows that the program's mask was cleared (§4.5 #8). A program that exits with `process.exit(3)` gives 3.
   - **Conditions the golden suite cannot express**: writing to a file without permission (skipped when running as root); on Linux, a directory entry whose name is not UTF-8, created at run time (macOS file systems reject such names); and a write past a small `RLIMIT_FSIZE`, which ends the program by `SIGXFSZ` with the default disposition and returns `other error` when the signal is ignored (§4.8 #7).
3. **Raw bytes and hosts**:
   - **Native and `wasmtime`**: `crates/driver/tests/wasm_vs_native.rs` compares the raw bytes of standard output and standard error, and the status, before any decoding, for programs that write bytes that are not UTF-8 with `io.write` and `io.write_err`, interleaved with `print` and `eprint`; that end with output lacking a final newline, through the end of `main` and through `process.exit`; and whose standard error must be empty.
   - **Node.js**: The smoke test of `RFC-0006` §4.12 #6 gains the same programs, each run once with separate streams and once with both on one pipe; programs that read variables set by the test, including an empty one, one holding a byte-order mark, one named `toString` (unset), and values with each kind of malformed UTF-8 sequence, compared with the native results (§4.6 #3); programs that write and list files and exit with status 3; a run through the loader without file-system options, the playground's configuration, expecting `not supported on this host`, `False`, and `None`; and loader callbacks that throw an error other than `EPIPE` (the program continues and exits with status 0) and that throw `EPIPE` (status 141, not a trap). The write policy of the generated `<stem>.js` (§4.13 #6) is tested where it applies, at `fs.writeSync`: a module preloaded with `node --require` replaces `fs.writeSync` with a wrapper and calls `syncBuiltinESMExports()` of `node:module`, so that the generated file, which imports `node:fs` as an ES module, sees the wrapper. In one run the wrapper writes at most one byte per call and fails once with `EAGAIN` and once with `EINTR`, and the test expects the complete output; in others it returns 0 once, or throws `EIO` once, and the test expects the rest of that request to be missing, the program to continue, and status 0; in the last it throws `EPIPE`, and the test expects status 141.
   - **Playground**: a test of the worker's decoding: stdout `c3`, stderr `21 0a`, stdout `a9` gives `�`, `!` and a newline, then `�`; stdout `c3`, stderr `a9` gives `��`; one character split across two consecutive writes to the same stream is joined; output that ends with stdout `c3` ends with `�`; and labels taken from `exitReason` for a program that writes `panic: x` to standard error and exits with status 101 (no `panic` label) and for a real panic.
   - **Fixed clocks**: a driver test under a `wasmtime` host whose clocks return fixed readings, among them a negative wall clock and one past 2^53 nanoseconds, checks the printed results of all four functions of `std.time` against §4.7 #2.
   - **Host interface**: tests of the `wasmtime` host with addresses at and above 2^31, with `ptr + len` past the end of memory, and with pending results of length zero (§4.13 #1–#2); and a test host whose `host_env_get` and `host_list_dir` return `-6`, expecting `panic: out of memory` and status 101 for `env.get` and `fs.list_dir`, with no `IoError` and no `None` (§4.13 #2).
4. **Runtime unit tests**: Message verbs; sorting and the UTF-8 check of directory names; the name checks of `env.get`; the range of `process.exit`; the conversion of §4.7 #2, including negative and large readings; the pending-result protocol; the flushes before writes to standard error and before `std.fs` operations, including that nothing is written when no output is pending; the order of errors of §4.8 #6, with failures injected at opening, writing, and closing; the write policy of §4.2 #9, with a writer that accepts one byte at a time, fails with `EINTR` and `EAGAIN`, makes no progress, and fails with another error; the handler's preservation of `errno` and its first-or-second decision; the setup of §4.5 #1, run in a child process with both signals blocked beforehand, checking that they are unblocked afterwards, and with a failure injected after the first `sigaction`, checking that the dispositions and the mask are restored and that the pipe stays open; the procedure of §4.4 #7 with the signal blocked in the caller's mask; and the descriptor check of §4.4 #5, run in a child process.
5. **Snapshots**: Existing IR and WAT snapshots show zero diff (§4.17 #1). New snapshots pin the lowering of `eprint`, with its arguments evaluated before `ty_eprint_begin`, and of `process.exit` (the call followed by `unreachable`).
6. **Gate**: Full CI (`fmt`, `clippy`, build, native and `wasmtime` golden tests), zero diff in existing snapshots, `web/build.sh`, `bench/compile_time.py --check`, the Go-comparison benchmarks with no regression, and the CI step of §4.15 #9 that fails unless the golden summary reports `0 ignored`.

### 4.21 Superseded decisions and documentation updates

Upon acceptance, these sections are updated:

- **`docs/DESIGN.md` §4.6**: `eprint` beside `print`; the standard library modules and their new items.
- **`docs/DESIGN.md` §6.2.1**: #1 lists the 14 host imports, the unsigned reading of their addresses, and the runtime's `ty_rt_exit_reason` export; #2 the loader's new options, `exitReason`, and the write policy of §4.2 #9; #5 and the paragraph after it the rule of §4.14, including its resource limits.
- **`docs/DESIGN.md` §7.1**: `# env:`, the cleared environment, and the temporary working directory of §4.15.
- **`docs/DESIGN.md` §8**: The `H1` row references this RFC.
- **`RFC-0006`**: §4.1 #4 (the six modules in the note), §4.3 #7 (the flush points of §4.2 #6), §4.4 #1 (the empty path is `not found` without asking the host, §4.8 #4), §4.5 #4–#5 (the verbs of §4.11), §4.9 #1 and #3 (unsigned addresses, the result `-6` of the new imports, and the loader's new options, §4.13), §4.11 (the rule of §4.14, with the inputs it adds, the file-size limit as a third resource limit beside memory and stack, and results too long for a wasm memory as a case of the memory limit, §4.14 #8), §4.12 #2 (each run uses a temporary directory), §4.12 #4 (the path constraint also covers writing, listing, and querying, §4.13 #8), and §4.15 #1 and #5 (the items designed here).
- **`RFC-0007`**: §4.8 #3 (the flush points of §4.2 #6) and §4.9 #4 (`SIGPIPE` is ignored by every program, §4.4).
- **`RFC-0009`**: §4.4 #1 (`io.write` and `io.write_err` also take `bytes | str`), §4.9 #3 (the empty path joins the NUL check), and §4.9 #5 (the functions it left to the next standard library RFC are designed here).
- **README**: The playground and WebAssembly sections describe standard error, the playground's empty environment, and its missing file system.

## 5. Drawbacks

1. **A new global name**: `eprint` takes a built-in name, which user code can still shadow (§4.16 #1), and gives a second way to write to standard error beside `io.write_err`.
2. **No line buffering**: A program that prints progress to standard output must call `io.flush()` to have it seen before its buffer fills, even on a terminal; Python and C flush a terminal at every newline.
3. **Overlapping statuses**: Statuses 1 and 101 can come from the runtime or from `process.exit`, so the number alone does not say what happened.
4. **`SIGPIPE` for everyone**: Ignoring it is a process-wide change: C code no longer dies on a closed pipe, and children inherit the ignored disposition unless whoever starts them resets it (§4.4 #4). As process 1 of a PID namespace, a program that should end by a signal ends with the equal exit status instead (§4.4 #7), which only a caller that inspects how a process ended can tell apart.
5. **Polling only**: A shutdown request is seen only when the program checks the flag, not while it blocks in a read; and signals exist only natively.
6. **Simple file writes**: Writes are neither atomic nor durable, and there is no appending and no creating directories yet.
7. **Awkward directory errors**: `list_dir` of a file reports `not found`, because `RFC-0006` §4.5 #4 maps `ENOTDIR` there; and one name that is not UTF-8 makes the whole listing fail.
8. **Silent queries**: `exists`, `is_file`, and `is_dir` turn every error into `False`, so `False` does not prove that nothing is there.
9. **Time without sleep or calendar**: No `sleep` and no dates; clock resolution depends on the host; and golden tests can assert only relations between readings.
10. **More host imports**: Every wasm host must provide 14 imports, and the generated `<stem>.js` grows.
11. **Stricter tests**: Golden cases cannot rely on any environment variable of the machine that runs them, and each run copies its case directory.
12. **More flush points**: Standard output is now flushed before every write to standard error and every `std.fs` operation, so a program that alternates `print` with logging or file access makes one more `write` per alternation than with a buffer that waits until it is full.
13. **Stricter call resolution**: A call of a constant named after a built-in compiled before and now reports an error (§4.16 #6), so such a program must rename the constant.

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
- **Wait on `EAGAIN`** (§4.2 #9), rather than counting it as a failed write: a standard stream that another process has put in non-blocking mode would then drop output at points that depend on flush timing, so the backends would write different bytes; waiting gives both the bytes of a blocking descriptor.
- **Flush before every `std.fs` operation** (§4.2 #8), rather than excluding from the two-backend rule the programs whose standard output is a file they also use. The check costs one load and branch, while the exclusion would make a common shell redirection (`prog > out.txt`) a case in which the backends may differ.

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

- **Option P1 *(Chosen)*: Ignore it in every program, and end the process by it on `EPIPE` from standard output or standard error** (§4.4), as Go does, with the steps of §4.4 #7, which also work as process 1 of a container. *Strengths*: `prog | head` behaves as before, while sockets and FIFOs report errors, and no library has to remember a flag on every socket. *Trade-offs*: A process-wide change that children inherit, and an exit status instead of a death by signal as process 1 (§5 #4).
- **Option P2: Leave the default, and handle `EPIPE` locally**: the network library sets `MSG_NOSIGNAL` on each `send` (Linux) or `SO_NOSIGPIPE` on each socket (macOS), and nothing changes globally. *Strengths*: No process-wide change and nothing for children to inherit. *Trade-offs*: A write to a FIFO through `fs.write_text`, and C code writing to sockets or pipes, would still kill the process, and every future library that writes to a socket must apply the flag itself.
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
- **The playground's labels** come from the reason the wasm runtime records (§4.13 #5, #7). Inferring the reason from the status and the last line on standard error would mislabel a program that writes `panic: ...` itself and exits with status 101, and miss a panic whose message spans lines; a native program's caller still sees only the status and the bytes, and this RFC promises nothing more there (§4.3 #4).
- **`typhoon run` catches `SIGINT` with a handler that does nothing** while the program runs (§4.5 #8). Ignoring the signal would be inherited by the program; forwarding signals would still leave `typhoon run` exposed in the window before the program starts; and replacing itself with the program would leave the temporary binary behind.

## 7. Unresolved questions

All questions below were resolved on 2026-12-13 (see §8; trade-offs in §6):

1. **Writing to standard error (§6.1)**: **E1 (Recommended)** a built-in `eprint(...)` formatted like `print`, with `io.write_err` for raw bytes vs. **E2** `io.eprint(...)`, which needs `import std.io` vs. **E3** `io.write_err(s)` only, with lines built by hand?
2. **File metadata (§6.2)**: **S1 (Recommended)** `exists`, `is_file`, and `is_dir` only, with `stat` added when a use needs it vs. **S2** also `fs.stat(path)` returning an opaque `FileInfo` with `size()` and `modified_ns()` now?

**To verify during implementation.** The following points have not been checked yet. The implementation PR reports them, and a result that contradicts this RFC reopens the corresponding detail:

- What the Rust standard library's start-up does on Unix in the current toolchain—ignoring `SIGPIPE`, reopening closed standard descriptors, installing a stack-overflow handler—and that `std::process::Command` restores `SIGPIPE` in children, which §4.4 follows and relies on. (`Command` keeps the parent's signal mask in the child, so §4.5 #8 clears it explicitly.)
- That `poll` returns `EINTR` on Linux and macOS when a handler installed with `SA_RESTART` runs, with a runtime unit test that interrupts `poll` with a signal (§4.5 #5).
- That a program running as process 1 in a container receives `SIGTERM` through its handler, that `docker stop` ends it within 2 s with status 0, and that a second signal and a closed pipe end it through §4.4 #7, measured in the container test of milestone `H3`; and that CI's Linux runner can create the PID namespace of §4.20 #2.
- Under Node.js: that the CI version passes `i64` imports as `BigInt`; that `process.env` decodes values that are not UTF-8 by the rule of §4.6 #3 for every kind of malformed sequence; how `fs.writeSync` reports short writes, `EAGAIN`, and `EPIPE` on descriptors 1 and 2; that Node.js ignores `SIGXFSZ`, so a write past the file-size limit fails with `EFBIG` (§4.14 #8); and that `readdirSync` with `encoding: "buffer"` returns names unchanged, each checked by the smoke test.
- That neither the native collector nor macOS's dynamic loader needs any environment variable, by running the golden suite in a cleared environment on both CI platforms (§4.15 #2).
- Which reason opening a directory for writing and listing a file produce on Linux, macOS, and Node.js (`is a directory` and `not found` in §4.8 #5 and §4.9 #3).
- The size growth of `libtyphoon_runtime.a`, `typhoon_rt.wasm`, and a native hello-world binary (§4.17 #6), and the cost of one `eprint` per request in the `H3` load test (§4.17 #5).

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | 2026-12-13 |
| **Status** | Accepted |
| **Outcome** | Accepted with the recommended option for both questions: (1) a built-in `eprint(...)` formatted like `print`, with `io.write_err` for raw bytes (§6.1 Option E1); (2) `exists`, `is_file`, and `is_dir` only, with `stat` added when a use needs it (§6.2 Option S1). The choices recorded in §6.3–§6.13 stand as written. |
| **Decision rationale** | The project maintainer approved the design with the recommended options for both questions. The points listed under *To verify during implementation* in §7 remain open: the implementation PR reports them, and a result that contradicts this RFC reopens the corresponding detail. |
