# RFC-0013: Standard Library Networking: Non-Blocking TCP and `poll` Event Loop

- **RFC Number**: 0013
- **Title**: Standard Library Networking: Non-Blocking TCP and `poll` Event Loop
- **Status**: Draft
- **Start Date**: 2026-12-13
- **Decision Date**: Pending
- **Depends on**: RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59)), RFC-0005 (Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60)), RFC-0006 (Accepted, [#69](https://github.com/Kilerd/typhoon/pull/69)), RFC-0007 (Accepted, [#70](https://github.com/Kilerd/typhoon/pull/70)), RFC-0009 (Accepted, [#74](https://github.com/Kilerd/typhoon/pull/74)), RFC-0010 (Accepted, [#75](https://github.com/Kilerd/typhoon/pull/75))
- **Related**: RFC-0008 (Enums and Pattern Matching, Accepted, [#72](https://github.com/Kilerd/typhoon/pull/72)), RFC-0011 (Compound Assignment, Accepted, [#78](https://github.com/Kilerd/typhoon/pull/78))
- **Implementation Order**: After RFC-0006, RFC-0007 (both implemented), RFC-0009, and RFC-0010 are implemented: `std.net` relies on `RFC-0009`'s `bytes` ABI and `bytes | str` parameters, and on `RFC-0010`'s ignored `SIGPIPE`, verb-based `IoError` messages, `std.signal` self-pipe, and `Targets::NativeOnly` diagnostic generalization. Independent of RFC-0008, RFC-0011, and source-level `std` modules (`std.net` lives in the compiler's virtual `std` table). Scheduled in milestone `H2` of `docs/DESIGN.md` §8.
- **Tracking**: [#84](https://github.com/Kilerd/typhoon/pull/84)

## 1. Summary

This RFC adds native-only, non-blocking TCP sockets and a pull-based `poll(2)` event loop in a new virtual standard library module `std.net`, plus one non-blocking error predicate on `std.io.IoError`:

1. **Low-level TCP and pull-based `Poller`**: `std.net` provides four opaque built-in types (`TcpListener`, `TcpStream`, `Poller`, `PollEvent`) created via factory functions (`net.listen`, `net.connect`, `net.poller`). High-level HTTP framing, `Handler` traits, and `serve<H>` belong to a later RFC (§6.1).
2. **Explicit, idempotent `close()` without finalizers**: All sockets are `O_NONBLOCK | FD_CLOEXEC`, accept literal IPv4/IPv6 `ip:port` addresses only (no DNS), and default to `SO_REUSEADDR`, `TCP_NODELAY`, `IPV6_V6ONLY=1`, and `backlog=128`. `close()` is idempotent and automatically detaches handles from every `Poller`; no Boehm GC finalizers are registered.
3. **Zero-copy `bytes` I/O (`RFC-0009`)**: `read_into(buf, max)` reads directly into `buf`'s spare capacity (panicking if `max <= 0` so `Ok(0)` uniquely means EOF); `write` and `write_from(data, start)` accept `bytes | str` without copying and perform one non-blocking write.
4. **Non-blocking errors and signal-safe polling**: `IoError` appends kinds `7..=13` (preserving `1..=6`) and adds an inline, zero-allocation `e.would_block() -> bool`; full kind inspection waits for `e.kind() -> IoErrorKind` after `RFC-0008` enums (§6.3). `Poller.wait(timeout_ms)` uses POSIX `poll(2)`, folds `POLLHUP | POLLERR` into readiness predicates, and polls/drains `RFC-0010`'s `std.signal` self-pipe so shutdown wakes promptly without spinning.
5. **Native-only, zero-diff, single binary**: Every `std.net` item is `Targets::NativeOnly` and rejected at compile time on wasm and in the playground (`RFC-0007`, `RFC-0010`). Programs not using `std.net` or `IoError.would_block` emit byte-identical LLVM IR and user wasm; `typhoon_rt.wasm` is byte-identical (+0 B); `crates/runtime` adds zero crates; native binaries add zero dynamic libraries.

## 2. Motivation

`RFC-0006`, `RFC-0009`, and `RFC-0010` provide byte buffers, unbuffered stderr logging, environment variables, monotonic clocks, file I/O, and shutdown signals. Milestones `H2` and `H3` (`docs/DESIGN.md` §8) still need non-blocking TCP sockets and an event loop to serve concurrent HTTP traffic on a single thread while enforcing idle timeouts and graceful `SIGTERM` shutdown.

Language-level concurrency is deferred to `M6` until escape analysis and GC design settle in `M5` (`docs/DESIGN.md` §2.3, §9 #3). A library-level `poll(2)` event loop meets web backend requirements now—scaling across cores via multiple processes or container replicas behind a TLS-terminating reverse proxy—without adding closures, trait objects, or scheduler changes to the language.

| Use (milestone) | Requirement | Provided by `std.net` |
|---|---|---|
| Concurrent HTTP server (`H2`, `H3`) | Serve concurrent peers on one thread without blocking | `listen`, `accept`, `Poller`, `read_into`, `write_from` |
| Slow-client isolation & 30 s idle timeout (`H2`, `H3`) | Silent peers never stall active ones; idle sockets close after 30 s | Non-blocking `read_into` + `would_block()`, `wait(timeout_ms)` + `time.monotonic_ns()` |
| Partial writes & static files (`H2`, `H3`) | Stream 50 KB+ cached `bytes` responses without blocking or O(n) slice copies | `write_from(data, start)` + `modify(token, readable, writable)` + `TCP_NODELAY` |
| Graceful stop (`H3`) | Wake on `SIGTERM`, stop accepting, drain in-flight responses, exit 0 within 2 s | `Poller.wait` + `std.signal` self-pipe + `listener.close()` |
| Loopback tests & self-checks (`H2`, `H3`) | Single-process golden tests and distroless health checks without `curl` | Literal `net.connect(addr, timeout_ms)` + `127.0.0.1:0` + `local_addr()` |

| Goal | Design consequence |
|---|---|
| Python-like readability | Familiar names (`listen`, `accept`, `connect`, `read_into`, `write`, `close`, `poller`, `wait`). |
| Rust-like strong typing | Distinct opaque types instead of raw `int` fds; fallible OS calls return `Result<T, IoError>`; caller bugs panic. |
| `struct`, not `class` | Zero closures or trait objects; connection state lives in plain `struct`s in `dict<int, Conn>`. |
| Compiled, single binary, fast builds | Virtual `std` table + thin POSIX `libc` FFI in `crates/runtime`; zero new crates or dynamic libraries. |
| Performance close to Go | Zero-copy `read_into` / `write_from`, inline 2-instruction `would_block()`, `TCP_NODELAY` by default. |
| Native and wasm parity | `Targets::NativeOnly` compile-time rejection on wasm and playground; `typhoon_rt.wasm` untouched. |

## 3. Guide-level explanation

Examples use the accepted syntax of `RFC-0001`–`RFC-0011` plus `std.net` and `IoError.would_block`. They handle `Result` via `RFC-0004`'s `?` and `is Ok` / `is Err` narrowing so every example compiles in `H2` without waiting for `RFC-0008`'s `match` (`B1`).

### 3.1 Single-process loopback round trip

A self-contained program that binds `127.0.0.1:0`, confirms empty non-blocking `accept` reports `would_block()`, connects from the same process, exchanges `"ping"` and `"pong"` via `Poller`, observes EOF after `server.close()`, and closes all handles:

```typhoon
import std.io
import std.net

fn accept_one(ln: net.TcpListener, p: net.Poller) -> Result<net.TcpStream, io.IoError> {
    while True {
        for ev in p.wait(5000)? {
            if ev.token() == 1 and ev.is_readable() {
                let s = ln.accept()
                if s is Ok { return Ok(s) }
                if not s.would_block() { return Err(s) }
            }
        }
    }
    panic("unreachable")
}

fn write_all(s: net.TcpStream, p: net.Poller, tok: int, data: str) -> Result<None, io.IoError> {
    let total = data.byte_len()
    let mut off = 0
    while off < total {
        let w = s.write_from(data, off)
        if w is Err {
            if not w.would_block() { return Err(w) }
            p.modify(tok, True, True)?
            let _ = p.wait(5000)?
            p.modify(tok, True, False)?
        } else {
            off += w
        }
    }
    return Ok(None)
}

fn read_n(s: net.TcpStream, p: net.Poller, tok: int, want: int) -> Result<str, io.IoError> {
    let buf = bytes()
    while len(buf) < want {
        for ev in p.wait(5000)? {
            if ev.token() == tok and ev.is_readable() {
                let n = s.read_into(buf, want - len(buf))
                if n is Err {
                    if not n.would_block() { return Err(n) }
                } else if n == 0 {
                    panic("unexpected eof")
                }
            }
        }
    }
    return Ok(buf.decode().expect("valid utf-8"))
}

fn read_to_eof(s: net.TcpStream, p: net.Poller, tok: int) -> Result<str, io.IoError> {
    let buf = bytes()
    let mut done = False
    while not done {
        for ev in p.wait(5000)? {
            if ev.token() == tok and ev.is_readable() {
                let n = s.read_into(buf, 4096)
                if n is Err {
                    if not n.would_block() { return Err(n) }
                } else if n == 0 {
                    done = True
                }
            }
        }
    }
    return Ok(buf.decode().expect("valid utf-8"))
}

fn main() -> Result<None, io.IoError> {
    let ln = net.listen("127.0.0.1:0")?
    let addr = ln.local_addr()?

    let empty = ln.accept()
    if empty is Err {
        print("before connect:", empty.would_block())
    }

    let client = net.connect(addr, 5000)?
    let p = net.poller()?
    p.register_listener(ln, 1)?

    let server = accept_one(ln, p)?
    ln.close()

    p.register(server, 2, True, False)?
    p.register(client, 3, True, False)?

    write_all(client, p, 3, "ping")?
    print("server received:", read_n(server, p, 2, 4)?)

    write_all(server, p, 2, "pong")?
    server.close()

    print("client received:", read_to_eof(client, p, 3)?)
    print("eof reached:", True)

    client.close()
    client.close()
    p.close()
    return Ok(None)
}
```

Expected output:

```text
before connect: True
server received: ping
client received: pong
eof reached: True
```

`ln.close()` and `server.close()` detach their handles from `p` automatically; closing `client` twice is a no-op; `write_all` advances a byte offset with `data.byte_len()` and `write_from(data, off)`.

### 3.2 Non-blocking echo server with 30 s idle timeouts

Each connection records its last activity via `time.monotonic_ns()` (`RFC-0010`), and `p.wait(wait_ms)` sleeps until the earliest idle deadline:

```typhoon
import std.io
import std.net
import std.time

const IDLE_NS: int = 30 * 1_000_000_000

struct IdleConn {
    stream: net.TcpStream
    last_ns: int
}

fn main() -> Result<None, io.IoError> {
    let ln = net.listen("127.0.0.1:8080")?
    let p = net.poller()?
    p.register_listener(ln, 0)?

    let conns: dict<int, IdleConn> = {}
    let buf = bytes()
    let mut seq = 1

    while True {
        let mut wait_ms = -1
        if len(conns) > 0 {
            let now = time.monotonic_ns()
            let mut dl = now + IDLE_NS
            for t in conns { dl = min(dl, conns[t].last_ns + IDLE_NS) }
            wait_ms = max(0, (dl - now + 999_999) // 1_000_000)
        }

        for ev in p.wait(wait_ms)? {
            let now = time.monotonic_ns()
            let t = ev.token()
            if t == 0 {
                while True {
                    let s = ln.accept()
                    if s is Err {
                        if s.would_block() { break }
                        return Err(s)
                    }
                    p.register(s, seq, True, False)?
                    conns[seq] = IdleConn(stream=s, last_ns=now)
                    seq += 1
                }
            } else if t in conns {
                let conn = conns[t]
                buf.clear()
                let n = conn.stream.read_into(buf, 4096)
                if n is Err {
                    if not n.would_block() { conns.pop(t).stream.close() }
                } else if n == 0 {
                    conns.pop(t).stream.close()
                } else {
                    conn.last_ns = now
                    let w = conn.stream.write(buf)
                    if w is Err {
                        if not w.would_block() { conns.pop(t).stream.close() }
                    }
                }
            }
        }

        let check_ns = time.monotonic_ns()
        for t in conns.keys() {
            if check_ns - conns[t].last_ns >= IDLE_NS {
                conns.pop(t).stream.close()
            }
        }
    }
    return Ok(None)
}
```

Silent peers never block active ones and are closed at 30 s. Servers sending large responses buffer pending bytes and switch to `writable=True`, as §3.3 shows.

### 3.3 Graceful shutdown and partial-write draining

Pairing `std.signal` (`RFC-0010`) with `Poller` wakes `p.wait(-1)` immediately on `SIGTERM` or `SIGINT`, closes the listener and idle connections, and drains in-flight responses within a 1.5 s grace window:

```typhoon
import std.io
import std.net
import std.signal
import std.time

const GRACE_NS: int = 1_500_000_000

struct LiveConn {
    stream: net.TcpStream
    out: bytes
    off: int
}

fn main() -> Result<None, io.IoError> {
    signal.catch_shutdown()

    let ln = net.listen("127.0.0.1:8080")?
    let p = net.poller()?
    p.register_listener(ln, 0)?

    let conns: dict<int, LiveConn> = {}
    let buf = bytes()
    let mut seq = 1
    let mut closing = False
    let mut deadline = 0

    while not (closing and len(conns) == 0) {
        if closing and time.monotonic_ns() >= deadline { break }
        let mut wait_ms = -1
        if closing {
            wait_ms = max(0, (deadline - time.monotonic_ns() + 999_999) // 1_000_000)
        }

        for ev in p.wait(wait_ms)? {
            let t = ev.token()
            if t == 0 and not closing {
                while True {
                    let s = ln.accept()
                    if s is Err {
                        if s.would_block() { break }
                        return Err(s)
                    }
                    p.register(s, seq, True, False)?
                    conns[seq] = LiveConn(stream=s, out=bytes(), off=0)
                    seq += 1
                }
            } else if t in conns {
                let conn = conns[t]
                if ev.is_readable() and len(conn.out) == 0 and not closing {
                    buf.clear()
                    let n = conn.stream.read_into(buf, 4096)
                    if n is Err {
                        if not n.would_block() { conns.pop(t).stream.close() }
                    } else if n == 0 {
                        conns.pop(t).stream.close()
                    } else {
                        conn.out.extend(
                            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                        )
                        p.modify(t, False, True)?
                    }
                } else if ev.is_writable() and len(conn.out) > 0 {
                    let w = conn.stream.write_from(conn.out, conn.off)
                    if w is Err {
                        if not w.would_block() { conns.pop(t).stream.close() }
                    } else {
                        conn.off += w
                        if conn.off >= len(conn.out) { conns.pop(t).stream.close() }
                    }
                }
            }
        }

        if not closing and signal.shutdown_requested() {
            closing = True
            deadline = time.monotonic_ns() + GRACE_NS
            ln.close()
            for t in conns.keys() {
                if len(conns[t].out) == 0 { conns.pop(t).stream.close() }
            }
        }
    }

    for t in conns.keys() { conns.pop(t).stream.close() }
    p.close()
    return Ok(None)
}
```

Because `p.wait` drains `std.signal`'s self-pipe on wake, subsequent `p.wait(wait_ms)` calls during the grace window sleep on socket readiness rather than busy-spinning.

### 3.4 WebAssembly and the playground

`std.net` is native-only; `--target wasm` and the playground reject any program that imports or calls it at compile time:

```text
$ typhoon build --target wasm server.ty
error: `std.net` is only available on the native target
note: the program uses native-only items at 2 more places
help: network sockets cannot be used in a WebAssembly program; build a native binary with `typhoon build server.ty`
```

In the playground, the help line reads `the playground runs WebAssembly; use the command-line compiler to use network sockets`. `IoError.would_block()` is portable (`Targets::Both`) and always returns `False` on wasm.

### 3.5 What the compiler rejects, and what panics

```typhoon
import std.net

# 1. error: cannot implement anything for the builtin type
# impl net.TcpStream { fn ping(self) {} }

fn bad_examples(a: net.TcpStream, b: net.TcpStream) {
    # 2. error: the type `std.net.TcpStream` has no constructor
    # let s = net.TcpStream()

    # 3. error: `std.net.TcpStream` values cannot be compared with `==`
    # print(a == b)

    # 4. error: expected `bytes` or `str`, found `int`
    # let _ = a.write(123)

    # 5. error: unused `Result` value
    # net.listen("127.0.0.1:0")
}
```

Runtime panics (exit status 101): `stream.read_into(buf, 0)` or `max < 0` → `panic: read_into max must be positive`; `stream.write_from(b"hi", -1)` or `start > byte_len(data)` → `panic: write_from start out of range`.

## 4. Reference-level design

> Each rule is stated once. Choices settled in §6 are specified directly here.

### 4.1 Complete API surface

Calls take positional arguments only (`RFC-0006` §4.1 #2). Every `std.net` item is `Targets::NativeOnly`; `IoError.would_block` is `Targets::Both`.

| Owner | Item / Method | Signature | Blocking? | Errors / Panics |
|---|---|---|---|---|
| `std.io.IoError` | `would_block` | `fn would_block(self) -> bool` | No | Never fails; `True` iff kind `7` (`would block`). |
| `std.net` | `TcpListener`, `TcpStream`, `Poller`, `PollEvent` | Opaque types (§4.2) | — | No constructors, fields, or traits. |
| `std.net` | `listen` | `fn listen(addr: str) -> Result<TcpListener, IoError>` | No | `invalid address`, `address in use`, `permission denied`, `other error`. |
| `std.net` | `connect` | `fn connect(addr: str, timeout_ms: int) -> Result<TcpStream, IoError>` | **Yes** (≤ `timeout_ms`) | `invalid address`, `connection refused`, `timed out`, `permission denied`, `other error`. |
| `std.net` | `poller` | `fn poller() -> Result<Poller, IoError>` | No | `other error` (reserved for future `epoll`/`kqueue`). |
| `TcpListener` | `accept` | `fn accept(self) -> Result<TcpStream, IoError>` | No | `would block`, `connection reset`, `other error` (closed, `EMFILE`). |
| `TcpListener` | `local_addr` | `fn local_addr(self) -> Result<str, IoError>` | No | `other error` (closed or OS error). |
| `TcpListener` | `close` | `fn close(self)` | No | Idempotent; detaches from all `Poller`s. |
| `TcpStream` | `read_into` | `fn read_into(self, buf: bytes, max: int) -> Result<int, IoError>` | No | **Panics** if `max <= 0` or overflow; `Ok(0)` on EOF; `would block`, `connection reset`, `other error`. |
| `TcpStream` | `write` | `fn write(self, data: bytes \| str) -> Result<int, IoError>` | No | Single non-blocking write (= `write_from(data, 0)`); `would block`, `broken pipe`, `connection reset`, `other error`. |
| `TcpStream` | `write_from` | `fn write_from(self, data: bytes \| str, start: int) -> Result<int, IoError>` | No | **Panics** if `start < 0` or `start > byte_len(data)`; single non-blocking write from byte offset `start`. |
| `TcpStream` | `peer_addr` | `fn peer_addr(self) -> Result<str, IoError>` | No | `other error` (closed or `ENOTCONN`). |
| `TcpStream` | `close` | `fn close(self)` | No | Idempotent; detaches from all `Poller`s. |
| `Poller` | `register_listener` | `fn register_listener(self, ln: TcpListener, token: int) -> Result<None, IoError>` | No | `other error` if closed, or duplicate active `token` or handle. |
| `Poller` | `register` | `fn register(self, s: TcpStream, token: int, readable: bool, writable: bool) -> Result<None, IoError>` | No | Same as `register_listener`. |
| `Poller` | `modify` | `fn modify(self, token: int, readable: bool, writable: bool) -> Result<None, IoError>` | No | `not found` if `token` absent/closed; `other error` if poller closed or `token` is a listener. |
| `Poller` | `unregister` | `fn unregister(self, token: int)` | No | Idempotent no-op if absent or closed. |
| `Poller` | `wait` | `fn wait(self, timeout_ms: int) -> Result<list<PollEvent>, IoError>` | **Yes** (≤ `timeout_ms`) | `other error` if closed or non-`EINTR` `poll(2)` failure; `Ok([])` on timeout, `EINTR`, or signal wake. |
| `Poller` | `close` | `fn close(self)` | No | Idempotent; drops registrations without closing sockets. |
| `PollEvent` | `token` | `fn token(self) -> int` | No | Never fails. |
| `PollEvent` | `is_readable`, `is_writable` | `fn is_readable(self) -> bool`, `fn is_writable(self) -> bool` | No | Never fails. |

`std.net` joins the virtual module list (`RFC-0006` §4.1 #1); the unknown-module note (`RFC-0010` §4.1 #3) lists `std.env`, `std.fs`, `std.io`, `std.net`, `std.process`, `std.signal`, and `std.time`. User files named `net.ty` are unaffected. All `Result`-returning calls obey `RFC-0004` §4.5 #2's unused-`Result` check.

### 4.2 Opaque handles, resource lifetime, and `close()`

1. **Type representation**: `TcpListener`, `TcpStream`, `Poller`, and `PollEvent` join `OpaqueKind::IoError` in `Type::Opaque(OpaqueKind)` (`crates/sema/src/types.rs:16, 90`): reference semantics (`docs/DESIGN.md` §4.2), null-pointer niche for `T | None`, `is_pointer_free == false` (GC-traced), no fields, no constructors, no `impl` blocks, and none of `Eq`, `Ord`, `Hash`, or `Repr` (only `x is None` / `x is not None` on `T | None`).
2. **Runtime records** (native only):
   - `TyTcpListener`: `{ fd: i32, local_addr: *mut u8 }` (`ty_alloc`; `fd == -1` once closed).
   - `TyTcpStream`: `{ fd: i32, peer_addr: *mut u8 }` (`ty_alloc`; `fd == -1` once closed).
   - `TyPoller`: `{ closed: u8, entries: *mut TyList }` where `entries` is a GC-traced `TyList` (`atomic = 0`) of `{ token: i64, events: i16, is_listener: u8, handle: *mut u8 }` pointing to `TyTcpListener`/`TyTcpStream`, plus a reusable `pollfd` scratch buffer.
   - `TyPollEvent`: `{ token: i64, readable: u8, writable: u8 }` (`ty_alloc_atomic`).
3. **Idempotent `close()` and automatic detachment**:
   - `TcpListener.close()` and `TcpStream.close()` return immediately if `fd < 0`; otherwise they set `fd = -1` and call POSIX `close(fd)` once (without retrying `EINTR`, §4.5 #3).
   - Because `TyPoller.entries` stores traced pointers to handle objects (not raw integer fds), setting `handle.fd = -1` immediately invalidates every `Poller` slot referencing that handle. `Poller` compacts out all `fd < 0` slots before `poll(2)` in `wait()` and before lookup/duplicate checks in `register_listener`, `register`, and `modify`.
   - This eliminates `POLLNVAL` spin loops if a caller closes a socket without calling `unregister()`, eliminates fd-reuse ABA bugs when the OS reassigns a closed fd number, and keeps registered handles alive under GC until unregistered, closed, or the `Poller` closes.
   - `Poller.close()` sets `closed = 1` and clears `entries` (releasing references without closing the registered sockets).
4. **Closed-handle operations**: Every fallible method checks `fd < 0` (or `closed != 0`) before any syscall and returns `Err` (`other error`, kind `6`). `close()` and `unregister()` are no-ops on closed handles.
5. **No Boehm GC finalizers**: Conservative scanning can pin dead handles via false pointers, and GC runs on memory pressure rather than descriptor pressure—risking `EMFILE` under low `NOFILE` limits (256 by default on macOS, 1024 in containers). Callers must call `close()` explicitly (§5 #1).

### 4.3 Virtual `std` table integration

`std.net` uses the compiler's virtual `std` table (`crates/sema/src/stdlib.rs`), requiring no source-level `std` loader.

- **Already supported** (`stdlib.rs`, `types.rs`): `StdItemKind::Type(OpaqueKind)`, `reject_opaque_ctor`, `check_opaque_method` lowering to `hir::ExprKind::StdCall`, and `StdItemKind::Fn(StdFn)`.
- **Extensions required**:
  1. Add `TcpListener`, `TcpStream`, `Poller`, `PollEvent` to `OpaqueKind` (`types.rs:16`). Restrict `is_printable` (`types.rs:605`), `Repr` (`traits.rs:990`), `protocols.rs:126`, and `compare_unsupported`'s `.message()` help (`exprs.rs:785-792`) to `OpaqueKind::IoError` so comparing `TcpStream` values emits no `.message()` hint.
  2. Add `"std.net"` to `STD_MODULES`, its 7 items to `STD_ITEMS` (`Targets::NativeOnly`), 20 `StdFn` variants (`IoErrorWouldBlock` + 3 free functions + 16 opaque methods), and dispatch arms in `check_opaque_method`.
  3. Reuse `RFC-0009` §4.4 #1 / `RFC-0010` §4.1 #2's `bytes | str` parameter check in `check_opaque_method` for `write` and `write_from`.
  4. Wire `Targets::NativeOnly` into `hir::Program.native_only_uses` and generalize `codegen-wasm/src/lib.rs` and `driver/src/link.rs` (§4.8).
- **Why `Handler` / `serve<H>` are excluded**: The virtual `std` table cannot declare Typhoon traits or generic functions; keeping `std.net` low-level avoids coupling to source-level `std` loading (§6.1).

### 4.4 Buffer I/O and `bytes` interop (`RFC-0009`)

1. **`read_into(buf: bytes, max: int) -> Result<int, IoError>`**:
   - Realizes `RFC-0009` §4.9 #5's buffer-filling ABI.
   - Panics with `read_into max must be positive` if `max <= 0`, ensuring `Ok(0)` uniquely means peer EOF.
   - Checks `fd >= 0` (closed → `Err` `other error` without touching `buf`), checks `needed = buf.len.checked_add(max)` (overflow → `panic: out of memory`), and calls `ty_list_grow(buf, 1, 1, needed)` so `buf.data[buf.len .. buf.len + max]` is writable unscanned memory.
   - Issues one non-blocking `read(fd, buf.data.add(buf.len), max)` (retrying `EINTR`): on `n > 0`, raises `buf.len += n` and returns `Ok(n)`; on `n == 0`, returns `Ok(0)` (EOF); on `n < 0`, leaves `buf.len` unchanged and returns `Err(IoError)` (any spare capacity grown stays unobservable, `RFC-0009` §4.11 #3). Steady-state reuse after `buf.clear()` allocates and copies nothing.
2. **`write(data)` and `write_from(data, start)`**:
   - `start` is a **byte offset** (matching `len(b)` for `bytes`, `s.byte_len()` for `str`, and prior `write`/`write_from` return counts—never a `str` code-point index).
   - Panics with `write_from start out of range` if `start < 0` or `start > byte_len(data)`.
   - Checks `fd >= 0` (closed → `Err` `other error`). If `start == byte_len(data)`, returns `Ok(0)` with no syscall.
   - Otherwise performs **at most one** non-blocking write of `[start .. byte_len(data)]` (`send(..., MSG_NOSIGNAL)` on Linux, `write(...)` on macOS, retrying `EINTR`) and returns `Ok(written)` (`1 <= written <= remaining`) or `Err(IoError)`. Never loops to finish partial writes; callers advance `off += written` and resume on `POLLOUT` without O(n) `bytes` slicing copies.
3. **`bytes | str` parameters**: User type annotations still allow only `T | None` (`docs/DESIGN.md` §3.10). Following `RFC-0009` §4.4 #1 and `RFC-0010` §4.1 #2, `write` and `write_from` accept either `bytes` or `str` as a compiler-internal parameter form, passing `(data, len)` for `bytes` and `(ptr + 16, byte_len)` in place for `str` (`RFC-0009` §4.10 #4), and reporting ``expected `bytes` or `str`, found `<T>` `` for any other type.

### 4.5 Non-blocking mode, `IoError`, `EINTR`, and `SIGPIPE`

1. **`O_NONBLOCK | FD_CLOEXEC`**: Set on every socket before returning to Typhoon code—atomically via `SOCK_NONBLOCK | SOCK_CLOEXEC` and `accept4(2)` on Linux, and via `fcntl(F_SETFL, O_NONBLOCK)` + `fcntl(F_SETFD, FD_CLOEXEC)` on macOS.
2. **`IoError` reasons and verbs**: Appends kinds `7..=13` to `RFC-0006` §4.5 #4 without modifying kinds `1..=6`:

| Kind | `<reason>` | Native POSIX / runtime mapping |
|---|---|---|
| 1 | `not found` | `ENOENT`, `ENOTDIR`, or unregistered token in `poller.modify` |
| 2 | `permission denied` | `EACCES`, `EPERM` |
| 3–5 | `is a directory`, `invalid UTF-8`, `not supported on this host` | *(unchanged)* |
| 6 | `other error` | any other `errno`, closed handle, duplicate registration, `EADDRNOTAVAIL` |
| 7 | `would block` | `EAGAIN`, `EWOULDBLOCK` |
| 8 | `connection reset` | `ECONNRESET`, `ECONNABORTED` |
| 9 | `broken pipe` | `EPIPE` |
| 10 | `address in use` | `EADDRINUSE` |
| 11 | `connection refused` | `ECONNREFUSED` |
| 12 | `invalid address` | malformed literal `ip:port` (checked before any syscall) |
| 13 | `timed out` | `ETIMEDOUT` or `net.connect` deadline expiry |

   Messages follow `RFC-0010` §4.11 (`<verb> <subject>: <reason>`), adding verbs `listen`, `accept`, `connect`, `poll`, and `addr` (`listen <addr>`, `accept <local_addr>`, `connect <addr>`, `read <peer_addr>`, `write <peer_addr>`, `poll poller`, `addr socket`; closed handles use subject `socket`). Only `e.would_block() -> bool` (`kind == 7`) is added (§6.3 Option E1).
3. **`EINTR` handling**:
   - `accept`, `read_into`, `write`, `write_from`: retry internally.
   - `net.connect`: retry `connect`/`poll` with remaining monotonic deadline.
   - `poller.wait`: do **not** retry; drain signal self-pipe if active and return `Ok([])`.
   - `close`: never retry (POSIX/Linux descriptor is already released).
4. **`SIGPIPE`**: `RFC-0010` §4.4 #1 ignores `SIGPIPE` globally in `ty_rt_init`, turning closed-peer writes into `EPIPE` (`broken pipe`). As defense-in-depth (including runtime unit tests), sockets also use `SO_NOSIGPIPE=1` on macOS and `MSG_NOSIGNAL` on Linux.

### 4.6 Event loop (`Poller`) and `std.signal` self-pipe

1. **Multiplexer**: Uses POSIX `poll(2)`, reusing `PollFd` and platform `NFds` (`c_ulong` on Linux, `c_uint` on macOS) from `crates/runtime/src/blocking.rs:23-36`.
2. **Registration**: `register_listener` watches `POLLIN`; `register` watches `(POLLIN if readable) | (POLLOUT if writable)`. After pruning `fd < 0` slots, duplicate active `token` or duplicate active handle `fd` returns `Err` (`poll poller: other error`), matching `epoll_ctl(EPOLL_CTL_ADD)` for future backend swaps. `modify` updates a stream's flags (`not found` if absent/closed, `other error` if poller closed or token is a listener). `unregister` is idempotent.
3. **`wait(timeout_ms)`**:
   - Returns `Err` (`other error`) if poller is closed. Prunes `fd < 0` slots.
   - `timeout_ms < 0` passes `-1` (infinite); `0` polls without blocking; `> 0` waits up to `timeout_ms` ms (clamping to `i32::MAX` per `poll(2)` call and looping against a monotonic deadline if larger). When `nfds == 0`, passes a valid non-null dummy pointer to `poll(dummy, 0, timeout)` to avoid null-pointer UB.
   - `poll == 0` → `Ok([])`; `poll < 0` with `EINTR` → drain self-pipe (#4) and return `Ok([])`; other `poll < 0` → `Err` (`other error`).
   - `poll > 0`: if hidden self-pipe slot 0 has `POLLIN`, drain self-pipe (#4) and return `Ok([])`. Otherwise return a `list<PollEvent>` with one entry per user slot having `revents != 0`:
     - `is_readable = (revents & (POLLIN | POLLHUP | POLLERR | POLLNVAL)) != 0`
     - `is_writable = (revents & (POLLOUT | POLLHUP | POLLERR | POLLNVAL)) != 0`
     Folding `POLLHUP | POLLERR` into both predicates guarantees peer close/reset wakes readers and writers uniformly on Linux and macOS; an event may be both readable and writable.
4. **Signal self-pipe (`RFC-0010` §4.5 #4)**: `crates/runtime` exposes an internal `signal_wakeup_fd() -> Option<c_int>` for `catch_shutdown()`'s non-blocking close-on-exec pipe. When `Some(rfd)`, `Poller.wait` puts `rfd` (`POLLIN`) at hidden slot 0, closing the race window between `signal.shutdown_requested()` and `poll(2)`. On wake (`POLLIN` on slot 0 or `EINTR`), `wait` drains `rfd` in a non-blocking `read` loop until `EAGAIN` before returning `Ok([])`, preventing 100% CPU spinning during the graceful-shutdown drain window (§3.3).

### 4.7 Addresses and socket options

1. **Literal `ip:port` only**: `net.listen` and `net.connect` parse `addr` via Rust `std::str::parse::<std::net::SocketAddr>()` (IPv4 `"a.b.c.d:port"`, bracketed IPv6 `"[addr]:port"`). Hostnames (including `"localhost:80"`), missing/invalid ports, whitespace, and NUL bytes fail before any syscall with `invalid address` (kind `12`). No DNS or NSS is invoked (§6.2).
2. **Default socket options**:
   - `SO_REUSEADDR = 1` on `TcpListener` before `bind` (fast restart over `TIME_WAIT`).
   - `IPV6_V6ONLY = 1` on IPv6 `TcpListener` before `bind` (identical Linux/macOS behavior).
   - `backlog = 128` in `listen(fd, 128)` (absorbs 50+ concurrent bursts, capped by `somaxconn`).
   - `TCP_NODELAY = 1` on every `TcpStream` (`accept` & `connect`; avoids ~40 ms Nagle + delayed-ACK stalls).
   - `SO_REUSEPORT` is **off** by default (avoids silently masking `EADDRINUSE`).
3. **`net.connect(addr, timeout_ms)`**: Opens non-blocking `FD_CLOEXEC` socket with `TCP_NODELAY=1`, calls `connect(2)`. Immediate success returns `Ok(stream)`; immediate non-`EINPROGRESS` error closes the socket and returns `Err`. On `EINPROGRESS`, waits in `poll(POLLOUT)` until ready or monotonic deadline (`timeout_ms < 0` waits without deadline): deadline expiry closes the socket and returns `timed out` (kind `13`); readiness checks `getsockopt(SOL_SOCKET, SO_ERROR)` (0 → `Ok(stream)`, non-zero → close and return mapped `Err`, normalizing Linux immediate vs. macOS async `ECONNREFUSED`).
4. **`local_addr` / `peer_addr`**: Calls `getsockname` / `getpeername` and formats via `SocketAddr::to_string()`: `"a.b.c.d:port"` or `"[rfc5952]:port"`, round-tripping directly into `listen` and `connect`.

### 4.8 Native-only classification, wasm, and playground

1. **Collection (`RFC-0007` §4.10 #1, `RFC-0010` §4.5 #6)**: All `std.net` items are `Targets::NativeOnly`. Every `import std.net`, `import std.net as ...`, `import std.net.<Item>`, and every call to a `std.net` free function across all modules and function bodies (including uninstantiated generics, trait defaults, and unreachable functions) is recorded in `hir::Program.native_only_uses` in module order then source order, deduplicated per span. (Any program calling methods on `std.net` opaque types necessarily imports `std.net` or its types, so qualification-time recording is complete.) `IoError.would_block` is `Targets::Both`.
2. **Diagnostics (`RFC-0007` §4.10 #2/#4, `RFC-0010` §4.5 #6)**: `NativeOnlyUse` (`crates/sema/src/ffi.rs:121`) carries a `kind` separating C `extern` calls from native-only virtual `std` uses (shared with `RFC-0010` `std.signal`):
   - Headline: `` `<display>` is only available on the native target`` (`std.net`, `std.net.<Item>`, or `net.listen`, etc.).
   - Primary label: `native-only standard library module` or `native-only standard library item`; secondary label `reached through this import` on the entry module's `import` when indirect.
   - Note when more uses exist: ``the program uses native-only items at <N> more place(s)`` (retaining `RFC-0007`'s `"the program calls C functions at ..."` when every use is an `extern` call).
   - CLI help: ``network sockets cannot be used in a WebAssembly program; build a native binary with `typhoon build <entry>` ``.
   - Playground help: ``the playground runs WebAssembly; use the command-line compiler to use network sockets``.
   - Golden directive: `# wasm: error only available on the native target` (`RFC-0007` §4.11 #1).
3. **`@link` scoping & parity**: `resolve_active_links` (`crates/driver/src/link.rs:53`) activates `@link` inputs only when `native_only_uses` contains a C `extern` call. Under `RFC-0007` §4.10 #6, programs using `std.net` are rejected on wasm at compile time; all other programs obey `RFC-0006` §4.11 / `RFC-0010` §4.14 unchanged.

### 4.9 Runtime ABI, zero-diff invariant, and costs

1. **Inline `IoError.would_block`**: `TyIoError` (`crates/runtime/src/io.rs:308`) puts `kind: i64` at offset `0` on both native and wasm32 (pinned with `const _: () = assert!(std::mem::offset_of!(TyIoError, kind) == 0);`). Both `codegen` (`load i64` + `icmp eq ..., 7`) and `codegen-wasm` (`i64.load offset=0` + `i64.const 7` + `i64.eq`) lower `would_block()` inline—2 instructions, zero allocations, and **zero wasm runtime exports**.
2. **Native-only runtime (`crates/runtime/src/net.rs`)**: Entirely gated with `#[cfg(not(target_arch = "wasm32"))]`, alongside kinds `7..=13` in `io.rs`. Exports `ty_net_*` C-ABI symbols using `RFC-0006` §4.8 #2's `*out` slot convention and `RFC-0009` §4.4 #3's `(data_ptr, len)` passing for `bytes | str`: `ty_net_listen`, `ty_net_connect`, `ty_net_listener_accept`, `ty_net_listener_local_addr`, `ty_net_listener_close`, `ty_net_stream_read_into`, `ty_net_stream_write_from` (shared by `write` with `start = 0`), `ty_net_stream_peer_addr`, `ty_net_stream_close`, `ty_net_poller_new`, `ty_net_poller_register_listener`, `ty_net_poller_register`, `ty_net_poller_modify`, `ty_net_poller_unregister`, `ty_net_poller_wait`, `ty_net_poller_close`, plus `ty_net_event_{token,is_readable,is_writable}` (or inline loads from `TyPollEvent`). Uses only `std::net::SocketAddr` and ~100 lines of `#[cfg(unix)] extern "C"`—**zero new crates** in `crates/runtime/Cargo.toml`.
3. **Zero-diff invariant**:
   - Programs not using `std.net` or `IoError.would_block` emit **byte-identical LLVM IR** and **byte-identical user wasm** (existing IR/WAT snapshots show zero diff: `codegen` emits `declare`s lazily on `StdCall`; `@main` and `_start` are unchanged; `codegen-wasm/src/rt.rs` adds zero variants).
   - **`typhoon_rt.wasm` is byte-identical (+0 B)**: zero code in `crates/runtime` compiles differently for `wasm32-unknown-unknown`.
4. **Single binary & expected costs** (exact numbers measured at implementation, §7):
   - **Dynamic libraries**: Zero added. All POSIX socket/`poll` symbols live in `libc.so.6` (Linux) and `/usr/lib/libSystem.B.dylib` (macOS), already in `allowed_dynamic_deps()` (`crates/driver/src/deps.rs:129`) and `bench/compile_time.py`.
   - **Compile time**: ~0 ms delta (static table rows only); `bench/compile_time.py --check` budgets unchanged.
   - **Native binary size**: Estimated +10–30 KB in `libtyphoon_runtime.a` and native binaries (linking does not currently strip unused runtime sections, `RFC-0006` §4.13 #2).
   - **Runtime**: Expected ~15–35 µs CPU per `/healthz` request (well inside 3,000 rps / 333 µs budget) and zero-copy 50 KB static responses with unscanned `ty_alloc_atomic` buffers; verified empirically in `H2`/`H3`.

### 4.10 Alignment with `H2` / `H3` web backend requirements

| `docs/DESIGN.md` §8 (`H2`/`H3`) Requirement | Supporting APIs | Verification plan |
|---|---|---|
| Single-thread `poll` loop as library; multi-process/replica scaling; TLS at reverse proxy | `listen`, `Poller`, `PollEvent`, non-blocking `TcpStream`, zero global poller state | Library-only design; no language concurrency changes. |
| Slow-client isolation & 30 s idle timeout; 400/404/405/431 (>8 KiB headers) | Non-blocking `read_into` + `would_block()`, `wait(timeout_ms)` + `time.monotonic_ns()`, `close()` | `driver/tests/net.rs` slow/idle tests + `H2` HTTP robustness suite. |
| Single-core load (50 conc. × 30 s: `/healthz` ≥ 3,000 rps, p99 ≤ 20 ms; 50 KB static ≥ 1,000 rps, p99 ≤ 50 ms; 0 err) & 1 h × 50 rps soak (RSS ≤ 64 MB; 500 idle p99 recorded) | `TCP_NODELAY=1`, `backlog=128`, reusable `bytes` (`read_into`, `ty_alloc_atomic`), zero-copy `write_from`, inline `would_block()`, 501 `pollfd`s ≈ 4 KB | Measured in `H2`/`H3` on a 1-CPU container with HTTP load generator and cgroup RSS sampling (never claimed before measurement). |
| Distroless image ≤ 40 MB; ready ≤ 1 s; `docker stop` (`SIGTERM`) exits ≤ 2 s with status 0 after draining | Single binary (zero new dynamic libs), `Poller.wait` + `std.signal` self-pipe wakeup & drain, `listener.close()`, `net.connect` | `driver/tests/net.rs` `SIGTERM` test + `H3` container tests. |

### 4.11 Testing strategy and Linux/macOS differences

All tests bind `"127.0.0.1:0"` + `local_addr()` (no fixed ports) and enforce a hard ≤ 5 s timeout killing spawned children on failure.

1. **Golden tests (`tests/run/`, `tests/fail/`)**: Every new case carries the milestone enforced by `CURRENT_MILESTONE` in `crates/driver/tests/golden.rs` when the PR lands (or raises `CURRENT_MILESTONE` in the same PR), never an unenforced future milestone, and CI asserts **`0 ignored`** (`RFC-0008` §4.11, `RFC-0010` §4.15 #9).
   - **`tests/run/` (`# wasm: error only available on the native target`)**: §3.1 loopback round trip; `write_from` at non-zero offsets (`bytes` and `str`, plus `start == byte_len`); `local_addr()` / `peer_addr()`; closed-handle errors and `modify` on missing token; directory case using `std.net` only inside an unreachable/uninstantiated function; panic cases (`# exit: 101`, `# stderr-exact:`) for `read_into(buf, 0)`, `read_into(buf, -1)`, `write_from(b"hi", -1)`, `write_from(b"hi", 3)`.
   - **`tests/run/` (portable, both backends)**: `IoError.would_block()` returning `False` on `fs.read_text("missing.txt")` natively and on `wasmtime`.
   - **`tests/fail/`**: Constructing each opaque type; `TcpStream == TcpStream` (confirming no `.message()` help); `impl net.TcpStream`; `stream.write(1)` / `write_from(1, 0)`; unused `Result` on each fallible function/method; unknown methods on each opaque type; `import std.os` listing all seven virtual modules.
2. **Driver tests (`crates/driver/tests/net.rs`)**: Slow client isolation + idle timeout; chunked partial reads and multi-MB partial writes forcing `would_block()` + `POLLOUT` + `write_from`; peer `SO_LINGER` RST (`connection reset` / `broken pipe`, no `SIGPIPE` crash); `net.connect` `connection refused`, `invalid address`, and `timed out`; `SIGTERM` waking a blocked `poller.wait(-1)` with an in-flight response draining cleanly without spinning and exiting 0 within 2 s; IPv6 `[::1]:0` loopback (when host supports IPv6); `check_binary_deps` pass on a `std.net` binary.
3. **Runtime unit tests (`crates/runtime`)**: Address parsing/formatting, kinds `7..=13` mapping, `TyIoError.kind` offset-0 static assert, `Poller` pruning/duplicate checks, `EINTR` paths.
4. **Linux vs. macOS platform differences** (verified on both CI OSes):

| Area | Linux | macOS | Normalization |
|---|---|---|---|
| `poll(2)` `nfds_t` | `c_ulong` | `c_uint` | Platform `type NFds` (`blocking.rs:29-33`). |
| `sockaddr_in` / `sockaddr_in6` | `sin_family: u16` | `sin_len: u8`, `sin_family: u8` | Platform `#[cfg]` `#[repr(C)]` structs. |
| Non-blocking / CLOEXEC | `SOCK_NONBLOCK \| SOCK_CLOEXEC`, `accept4` | `socket`/`accept` + `fcntl` | Platform `#[cfg]` helpers. |
| Per-socket `SIGPIPE` | `send(..., MSG_NOSIGNAL)` | `setsockopt(SO_NOSIGPIPE, 1)` | Layered over `RFC-0010` global `SIG_IGN`. |
| `errno` numbers | `EAGAIN=11`, `EINPROGRESS=115`, `ECONNREFUSED=111` | `EAGAIN=35`, `EINPROGRESS=36`, `ECONNREFUSED=61` | Platform `#[cfg]` constants / `Error::kind()`. |
| Non-blocking `connect` to closed port | Often immediate `ECONNREFUSED` | Typically `EINPROGRESS` → `poll` → `SO_ERROR` | Both paths return kind `11` (`connection refused`). |
| `POLLHUP` / `POLLERR` flags | Platform-specific on EOF/RST | Platform-specific on EOF/RST | Folded into both `is_readable()` and `is_writable()`. |
| IPv6 dual-stack default | `IPV6_V6ONLY=0` | Platform-dependent | Explicit `IPV6_V6ONLY=1` before `bind`. |
| Default `RLIMIT_NOFILE` | 1024+ | 256 | Explicit `close()`, no finalizers. |

5. **CI gate**: `fmt`, `clippy`, unit tests, native + `wasmtime` golden suites (`0 ignored`), `driver/tests/net.rs` on Linux and macOS, zero diff on existing IR/WAT snapshots and `typhoon_rt.wasm`, `web/build.sh`, and `bench/compile_time.py --check`.

### 4.12 Relationships to other RFCs and evolution

- **`RFC-0006`, `RFC-0007`, `RFC-0009`, `RFC-0010`**: Extends `RFC-0006`'s virtual table, `OpaqueKind`, and `IoError` (appending `7..=13`); reuses `RFC-0007`'s native-only mechanism and dynamic-dependency allowlist; uses `RFC-0009`'s `bytes` ABI and `bytes | str` parameters; builds on `RFC-0010`'s ignored `SIGPIPE`, `IoError` verbs, `std.signal` self-pipe, and `std.time.monotonic_ns()`.
- **`RFC-0008` and `RFC-0011`**: Independent. After `RFC-0008` + `@non_exhaustive`, `IoError` can add `e.kind() -> IoErrorKind` additively while keeping `e.message()` and `e.would_block()`. `PollEvent` keeps independent boolean predicates because readability and writability can occur together.
- **`RFC-0012` (in review)**: Not a dependency (`std.net` is virtual); once `RFC-0012` lands, source `std` modules can import `std.net` directly.
- **A later RFC (`std.http` and `std.json`)**: Depends on the exact §4.1 surface (`listen`, `accept`, `local_addr`, `connect`, `read_into`, `write`, `write_from`, `peer_addr`, `close`, `poller`, `register_listener`, `register`, `modify`, `unregister`, `wait`, `PollEvent`, `IoError.would_block`) to build HTTP/1.1 parsing, framing, static files, `Handler`, and `serve<H>`.
- **Future `epoll` / `kqueue` and `M6` concurrency**: Because `Poller` is opaque, `net.poller()` already returns `Result<Poller, IoError>`, registrations are stateful with `epoll_ctl`-compatible duplicate semantics, and zero global `last_error` or poller state exists (`RFC-0007` §4.9 #2), upgrading `Poller` to `epoll`/`kqueue` or running one `Poller` per thread in `M6` requires zero signature changes.

### 4.13 Documentation updates upon acceptance

Update `docs/DESIGN.md` §4.1 and §4.6 (`std.net` types/functions/methods and `IoError.would_block`), §6.2.1 (`std.net` native-only), and §8 (link `RFC-0013` in `H2`), and cross-reference `RFC-0006` §4.1 #4 and §4.5 #4.

### 4.14 Future possibilities

All additive: `epoll`/`kqueue` internals for `Poller` (§4.12); `net.listen_with` (`backlog`, `SO_REUSEPORT`), `stream.set_nodelay`, `stream.shutdown_write`; separate `net.resolve(host)` DNS API; `UdpSocket` and Unix domain sockets; `IoError.kind() -> IoErrorKind`.

## 5. Drawbacks

1. **Manual `close()` and descriptor leaks**: Without GC finalizers (§4.2 #5), forgetting `close()` leaks OS descriptors until process exit or `EMFILE` (default 256 on macOS).
2. **O(n) `poll(2)` scaling**: Fine for `H2`/`H3` (50–500 connections, ~4 KB `pollfd` array), but 10,000+ mostly-idle connections will eventually need `epoll`/`kqueue` (§4.14).
3. **Low-level loop boilerplate until a later RFC adds `std.http`**: Raw TCP servers write an explicit ~40-line `Poller` loop (§3.2–§3.3).
4. **No DNS, TLS, UDP, or Unix sockets in v1**: Literal `ip:port` only; TLS lives at the reverse proxy.
5. **Reduced differential coverage**: `std.net` golden tests execute natively and assert compile-time rejection on wasm.
6. **Binary size for all native programs**: Links `crates/runtime/src/net.rs` (~10–30 KB estimated) until unused-section stripping is enabled.

## 6. Alternatives

§6.1–§6.3 record the primary design axes; §6.4–§6.7 record supporting engineering choices. Chosen options are marked *(Chosen)*.

### 6.1 API layering *(Chosen)*

- **Option A1 *(Chosen)*: Low-level non-blocking TCP + pull `Poller` in `std.net`; `Handler` trait + `serve<H>` in a later RFC**. Works in the virtual `std` table with zero language changes and zero dependency on source-level `std` modules; gives the HTTP layer full control over timeouts, framing, partial writes, and graceful shutdown. Trade-off: manual loop for raw TCP (§5 #3).
- **Option A2: Include `TcpHandler` trait and `serve<H>` in `std.net` now**. Forces an immediate dependency on source-level `std` modules (the virtual table cannot declare traits or generics) and couples raw TCP to a framing abstraction that belongs in HTTP.

### 6.2 Client `net.connect` scope *(Chosen)*

- **Option C1 *(Chosen)*: Include literal-address `net.connect(addr, timeout_ms)` without DNS**. Enables single-process loopback golden tests in `tests/run/` and container self-healthchecks without blocking `getaddrinfo` or runtime NSS shared-library loading. Trade-off: no hostnames in v1 (§4.14).
- **Option C2: Server-only (`listen`/`accept` only)**. Prevents self-contained `tests/run/` loopback cases, pushing all tests into Rust driver tests.
- **Option C3: `connect` with blocking `getaddrinfo` DNS**. Stalls the single-threaded event loop on slow DNS and pulls dynamic glibc NSS modules (`libnss_*`) into minimal distroless containers.

### 6.3 `IoError` predicates *(Chosen)*

- **Option E1 *(Chosen)*: Append kinds `7..=13` and add only `e.would_block() -> bool`**. Supplies the one hot-path predicate needed by non-blocking loops without duplicating future `e.kind() -> IoErrorKind`. Trade-off: callers distinguishing other network errors before enums land inspect `e.message()`.
- **Option E2: Add individual `is_*()` methods for every network error kind**. Adds six permanent methods superseded by `e.kind()` once enums arrive.

### 6.4 Handle representation *(Chosen)*

- **Option H1 *(Chosen)*: Four `Type::Opaque(OpaqueKind)` types** (§4.2). Prevents fd mix-ups and fd-reuse ABA bugs without needing source `std` modules.
- **Option H2: Raw `int` descriptors**. Untyped; closing and reusing an fd silently corrupts `Poller` entries.
- **Option H3: Ordinary Typhoon `struct`s**. Exposes internal fields or requires source `std` modules.

### 6.5 Multiplexer backend *(Chosen)*

- **Option P1 *(Chosen)*: POSIX `poll(2)` behind opaque `Poller`** (§4.6). One portable implementation on Linux and macOS CI, ~4 KB for 501 fds, drop-in upgradable to `epoll`/`kqueue`.
- **Option P2: `epoll` + `kqueue` from day one**. Two kernel state machines with platform edge cases, unnecessary at 50–500 connections.

### 6.6 Resource release *(Chosen)*

- **Option R1 *(Chosen)*: Explicit idempotent `close()` with automatic `Poller` detachment; no finalizers** (§4.2). Deterministic under macOS's 256-fd limit.
- **Option R2: Boehm `GC_register_finalizer`**. Unreliable under conservative scanning and allocation-driven GC; risks `EMFILE`.

### 6.7 Runtime integration *(Chosen)*

- **Option I1 *(Chosen)*: Virtual `std` table (`stdlib.rs` + `StdCall`) + thin `extern "C"` in `crates/runtime`**. Directly handles `bytes`, `bytes | str`, `Result<T, IoError>`, `list<PollEvent>`, and opaque methods with zero new runtime crates.
- **Option I2: Typhoon `extern` blocks over C shims**. Blocked by `RFC-0007` FFI v1 type limits and requires source `std` modules.

## 7. Unresolved questions

None. The three design axes (API layering, `net.connect` scope, and `IoError` predicates) are settled as Options A1, C1, and E1 in §4 and §6.

**To verify during implementation.** The following points have not yet been tested against the toolchain; the implementation PR (and `H2`/`H3` benchmarks) will report them, and any finding that contradicts this RFC reopens the corresponding detail:

1. **Final `RFC-0009` and `RFC-0010` internal runtime hooks**: Verify exact symbol signatures for `bytes` growth (`ty_list_grow`), verb-parameterized `io_error_new`, and `std.signal`'s `signal_wakeup_fd()` accessor once those accepted RFCs merge into `crates/runtime`.
2. **Linux and macOS `poll(2)` `revents`, signal wakeups, and loopback**: Verify in runtime unit tests, `tests/run/`, and `crates/driver/tests/net.rs` on both CI platforms: (a) `POLLHUP`/`POLLERR` on EOF and `SO_LINGER` RST, (b) immediate vs. `EINPROGRESS`+`SO_ERROR` `ECONNREFUSED` in `net.connect`, (c) zero lost wakeups and zero drain-loop spinning under `SA_RESTART` with `std.signal`'s self-pipe, and (d) single-process loopback `listen` + `connect`.
3. **Sizes, compile-time budgets, and single-core load/soak metrics**: Report before/after sizes of `libtyphoon_runtime.a`, `typhoon_rt.wasm` (confirming +0 B), and a native hello-world binary, plus `bench/compile_time.py --check`. In `H2`/`H3`, measure single-core 50-concurrency throughput/p99, 500 idle keep-alive p99, and 1 h × 50 rps soak RSS (tuning `GC_set_free_space_divisor` if conservative retention climbs).

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | Pending |
| **Status** | Draft |
| **Outcome** | Pending maintainer review and acceptance. |
| **Decision rationale** | Pending. |
