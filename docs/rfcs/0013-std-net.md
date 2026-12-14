# RFC-0013: Standard Library Networking: Non-Blocking TCP and `poll` Event Loop

- **RFC Number**: 0013
- **Title**: Standard Library Networking: Non-Blocking TCP and `poll` Event Loop
- **Status**: Accepted
- **Start Date**: 2026-12-13
- **Decision Date**: 2026-12-13
- **Depends on**: RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59)), RFC-0005 (Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60)), RFC-0006 (Accepted, [#69](https://github.com/Kilerd/typhoon/pull/69)), RFC-0007 (Accepted, [#70](https://github.com/Kilerd/typhoon/pull/70)), RFC-0009 (Accepted, [#74](https://github.com/Kilerd/typhoon/pull/74)), RFC-0010 (Accepted, [#75](https://github.com/Kilerd/typhoon/pull/75)), RFC-0011 (Accepted, [#78](https://github.com/Kilerd/typhoon/pull/78))
- **Related**: RFC-0008 (Enums and Pattern Matching, Accepted, [#72](https://github.com/Kilerd/typhoon/pull/72)), RFC-0012 (Source-Level Standard Library Modules, Accepted, [#82](https://github.com/Kilerd/typhoon/pull/82))
- **Implementation Order**: After RFC-0006, RFC-0007 (implemented), and `H1` (RFC-0009, RFC-0010, RFC-0011): `std.net` relies on `RFC-0009` `bytes` ABI and `bytes | str` parameters, `RFC-0010` ignored `SIGPIPE`, `IoError` verbs, `std.signal` self-pipe, and `Targets::NativeOnly` diagnostics, plus `RFC-0011` `+=` in examples and golden tests. Independent of RFC-0008 and source-level `std` modules (`std.net` uses the virtual `std` table). Milestone `H2` (`docs/DESIGN.md` §8).
- **Tracking**: [#84](https://github.com/Kilerd/typhoon/pull/84)

## 1. Summary

This RFC adds native-only, non-blocking TCP sockets and a `poll(2)` event loop in virtual module `std.net`, plus `IoError.would_block()`:

1. **Low-level TCP & pull `Poller`**: Four opaque types (`TcpListener`, `TcpStream`, `Poller`, `PollEvent`) created via `net.listen`, `net.connect` (literal `ip:port`, no DNS), and `net.poller`. HTTP framing, `Handler`, and `serve<H>` belong to a later RFC (§6.1).
2. **Explicit `close()` & `shutdown_write()`, no finalizers**: Non-blocking, close-on-exec sockets (§4.5 #1, §4.7); idempotent `close()` auto-detaches from every `Poller`; `shutdown_write()` sends FIN for clean peer draining (§4.4 #4, §4.10); no GC finalizers.
3. **Zero-copy `bytes` I/O (`RFC-0009`)**: `read_into(buf, max)` fills `buf` directly (`max <= 0` panics so `Ok(0)` uniquely means EOF); `write`/`write_from(data, start)` accept `bytes | str` in place for single non-blocking writes.
4. **Scoped errors & signal-safe polling**: `IoError` appends kinds `7..=13` for `std.net` only (`std.fs`/`std.io` unchanged) and adds inline `e.would_block() -> bool`; `e.kind()` waits for `RFC-0008` enums (§6.3). `Poller.wait` uses `poll(2)` (§4.6 #3), folds `POLLHUP | POLLERR`, and polls/drains `RFC-0010`'s `std.signal` self-pipe.
5. **Native-only, zero-diff, single binary**: All `std.net` items are `Targets::NativeOnly` (compile-time error on wasm/playground). Unaffected programs emit byte-identical LLVM IR and user wasm; `typhoon_rt.wasm` adds +0 B with unchanged exports and function bodies; zero new runtime crates or dynamic libs.

## 2. Motivation

`RFC-0006`, `RFC-0009`, and `RFC-0010` supply byte buffers, stderr logging, env vars, clocks, files, and shutdown signals. Milestones `H2`/`H3` (`docs/DESIGN.md` §8) still need non-blocking TCP and an event loop to serve concurrent HTTP traffic on one thread with idle timeouts, clean error delivery, and graceful `SIGTERM` exit. Language-level concurrency waits for `M6` (`docs/DESIGN.md` §2.3, §9 #3); a library-level `poll(2)` loop serves web workloads now—scaling via multiple processes on distinct ports behind a TLS-terminating reverse proxy, or multiple container replicas—without closures, trait objects, or scheduler changes.

| Goal | Design consequence |
|---|---|
| Python-like readability | Familiar names (`listen`, `accept`, `connect`, `read_into`, `write`, `shutdown_write`, `close`, `poller`, `wait`). |
| Rust-like strong typing | Opaque handles instead of raw `int` fds; OS errors return `Result<T, IoError>`; caller bugs panic. |
| `struct`, not `class` | No closures/trait objects; connection state lives in `struct`s in `dict<int, Conn>`. |
| Single binary & speed | Virtual `std` + thin `libc` FFI; zero new crates/dynamic libs; zero-copy `bytes` I/O, inline `would_block()`, `TCP_NODELAY`. |
| Native/wasm parity | `Targets::NativeOnly` compile-time error on wasm/playground; `typhoon_rt.wasm` exports/bodies unchanged. |

## 3. Guide-level explanation

Examples use `RFC-0001`–`RFC-0011` syntax plus `std.net` and `IoError.would_block`, using `RFC-0004` `?` and `is Ok`/`is Err` narrowing so they compile in `H2` without waiting for `RFC-0008` `match` (`B1`).

### 3.1 Single-process loopback round trip

Binds `127.0.0.1:0`, checks `would_block()` on empty `accept`, connects from the same process, exchanges `"ping"`/`"pong"` through `Poller`, half-closes with `shutdown_write()` so the peer sees EOF, and closes all handles:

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
    if empty is Err { print("before connect:", empty.would_block()) }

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
    server.shutdown_write()?

    print("client received:", read_to_eof(client, p, 3)?)
    print("eof reached:", True)
    server.close()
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

`ln.close()` and `server.close()` auto-detach from `p`; double `client.close()` is a no-op; `write_all` uses `data.byte_len()` with `write_from(data, off)`.

### 3.2 Non-blocking echo server with 30 s idle timeouts

Tracks per-connection activity with `time.monotonic_ns()`. Transient peer aborts on `accept` are absorbed inside the runtime (§4.5 #3); this minimal example exits on listener-level resource errors such as `EMFILE` (production servers unregister and back off instead, as §3.3 demonstrates):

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
                        # Production servers back off instead of exiting; see §3.3 and §4.5 #3.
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
            if check_ns - conns[t].last_ns >= IDLE_NS { conns.pop(t).stream.close() }
        }
    }
    return Ok(None)
}
```

Silent peers never block active ones and close at 30 s. For large responses, buffer partial writes with `writable=True` (§3.3).

### 3.3 Graceful shutdown, partial-write draining, and `EMFILE` backoff

Pairs `std.signal` (`RFC-0010`) with `Poller` to wake `p.wait(-1)` on `SIGTERM`/`SIGINT`, drain queued responses within a 1.5 s grace window, and recover from `EMFILE` without spinning by unregistering the listener for a 100 ms backoff while active connections continue to run and free descriptors:

```typhoon
import std.io
import std.net
import std.signal
import std.time

const GRACE_NS: int = 1_500_000_000
const ACCEPT_BACKOFF_NS: int = 100_000_000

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
    let mut accept_paused = False
    let mut accept_resume_ns = 0

    while not (closing and len(conns) == 0) {
        if closing and time.monotonic_ns() >= deadline { break }
        let mut wait_ms = -1
        if closing {
            wait_ms = max(0, (deadline - time.monotonic_ns() + 999_999) // 1_000_000)
        } else if accept_paused {
            wait_ms = max(0, (accept_resume_ns - time.monotonic_ns() + 999_999) // 1_000_000)
        }

        for ev in p.wait(wait_ms)? {
            let t = ev.token()
            if t == 0 and not closing {
                while True {
                    let s = ln.accept()
                    if s is Err {
                        if not s.would_block() {
                            eprint("accept paused:", s.message())
                            p.unregister(0)
                            accept_paused = True
                            accept_resume_ns = time.monotonic_ns() + ACCEPT_BACKOFF_NS
                        }
                        break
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
        if accept_paused and not closing and time.monotonic_ns() >= accept_resume_ns {
            p.register_listener(ln, 0)?
            accept_paused = False
        }
    }
    for t in conns.keys() { conns.pop(t).stream.close() }
    p.close()
    return Ok(None)
}
```

On sustained `EMFILE`, `p.unregister(0)` removes the readable listener immediately so `p.wait(wait_ms)` sleeps instead of spinning or flooding stderr, while existing connections finish and release descriptors; once `accept_resume_ns` arrives (and `not closing`), the listener is re-registered. On `SIGTERM`, `p.wait` drains `std.signal`'s self-pipe so the grace window sleeps cleanly. This template drains connections with an already-queued response (`len(conn.out) > 0`) and immediately closes idle or half-read connections without draining any unaccepted kernel queue before `ln.close()`; the exact HTTP definition of an in-flight request belongs to a later RFC.

### 3.4 WebAssembly and the playground

`std.net` is native-only; `--target wasm` and the playground reject any program using it at compile time:

```text
$ typhoon build --target wasm server.ty
error: `std.net` is only available on the native target
note: the program uses native-only items at 2 more places
help: network sockets cannot be used in a WebAssembly program; build a native binary with `typhoon build server.ty`
```

In the playground, help reads `the playground runs WebAssembly; use the command-line compiler to use network sockets`. `IoError.would_block()` is `Targets::Both` and returns `False` on wasm.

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

Panics (exit 101): `read_into(buf, max <= 0)` → `panic: read_into max must be positive`; `write_from(data, start)` with `start < 0` or `start > byte_len(data)` → `panic: write_from start out of range`.

## 4. Reference-level design

> Each rule is stated once. Choices settled in §6 are specified directly here.

### 4.1 Complete API surface

Calls take positional arguments only (`RFC-0006` §4.1 #2). Every `std.net` item is `Targets::NativeOnly`; `IoError.would_block` is `Targets::Both`.

| Owner | Item / Method | Signature | Blocks? | Errors / Panics |
|---|---|---|---|---|
| `IoError` | `would_block` | `fn would_block(self) -> bool` | No | `True` iff kind `7`. |
| `std.net` | `TcpListener`, `TcpStream`, `Poller`, `PollEvent` | Opaque types (§4.2) | — | No constructors, fields, or traits. |
| `std.net` | `listen` | `fn listen(addr: str) -> Result<TcpListener, IoError>` | No | `invalid address`, `address in use`, `permission denied`, `other error`. |
| `std.net` | `connect` | `fn connect(addr: str, timeout_ms: int) -> Result<TcpStream, IoError>` | Yes | `invalid address`, `connection refused`, `timed out`, `permission denied`, `other error`. |
| `std.net` | `poller` | `fn poller() -> Result<Poller, IoError>` | No | `other error` (for future `epoll`/`kqueue`). |
| `TcpListener` | `accept` | `fn accept(self) -> Result<TcpStream, IoError>` | No | See §4.5 #3; `would block`; `other error` (`EMFILE`…/closed). |
| `TcpListener` | `local_addr` | `fn local_addr(self) -> Result<str, IoError>` | No | Cached bound address; `other error` if closed. |
| `TcpListener` | `close` | `fn close(self)` | No | Idempotent; auto-detaches from all `Poller`s. |
| `TcpStream` | `read_into` | `fn read_into(self, buf: bytes, max: int) -> Result<int, IoError>` | No | **Panics** `max <= 0`/overflow; `Ok(0)` EOF; `would block`, `connection reset`, `other error`. |
| `TcpStream` | `write` | `fn write(self, data: bytes \| str) -> Result<int, IoError>` | No | = `write_from(data, 0)`; `would block`, `broken pipe`, `connection reset`, `other error`. |
| `TcpStream` | `write_from` | `fn write_from(self, data: bytes \| str, start: int) -> Result<int, IoError>` | No | **Panics** `start` out of `[0, byte_len]`; single non-blocking write. |
| `TcpStream` | `shutdown_write` | `fn shutdown_write(self) -> Result<None, IoError>` | No | `shutdown(fd, SHUT_WR)` (FIN, read stays open); `other error`. |
| `TcpStream` | `peer_addr` | `fn peer_addr(self) -> Result<str, IoError>` | No | Cached peer address; `other error` if closed. |
| `TcpStream` | `close` | `fn close(self)` | No | Idempotent; auto-detaches from all `Poller`s. |
| `Poller` | `register_listener` | `fn register_listener(self, ln: TcpListener, token: int) -> Result<None, IoError>` | No | `other error` if closed or duplicate active `token`/handle. |
| `Poller` | `register` | `fn register(self, s: TcpStream, token: int, readable: bool, writable: bool) -> Result<None, IoError>` | No | Same as `register_listener`. |
| `Poller` | `modify` | `fn modify(self, token: int, readable: bool, writable: bool) -> Result<None, IoError>` | No | `not found` if absent/closed; `other error` if poller closed or listener token. |
| `Poller` | `unregister` | `fn unregister(self, token: int)` | No | Idempotent no-op if absent/closed. |
| `Poller` | `wait` | `fn wait(self, timeout_ms: int) -> Result<list<PollEvent>, IoError>` | Yes | See §4.6 #3; `other error` if closed/non-`EINTR`; `Ok([])` on timeout/`EINTR`/signal. |
| `Poller` | `close` | `fn close(self)` | No | Idempotent; clears registrations without closing sockets. |
| `PollEvent` | `token`, `is_readable`, `is_writable` | `-> int`, `-> bool`, `-> bool` | No | Never fail. |

`std.net` joins the virtual module list (`RFC-0006` §4.1 #1); the unknown-module note (`RFC-0010` §4.1 #3) lists `std.env`, `std.fs`, `std.io`, `std.net`, `std.process`, `std.signal`, `std.time`. User files named `net.ty` are unaffected. All `Result`-returning calls obey `RFC-0004` §4.5 #2.

### 4.2 Opaque handles, resource lifetime, and `close()`

1. **Representation**: `TcpListener`, `TcpStream`, `Poller`, and `PollEvent` join `OpaqueKind::IoError` in `Type::Opaque(OpaqueKind)` (`crates/sema/src/types.rs:16, 90`): reference semantics (`docs/DESIGN.md` §4.2), null-pointer niche for `T | None`, `is_pointer_free == false`, no fields/constructors/`impl`, and none of `Eq`, `Ord`, `Hash`, or `Repr` (only `is None`/`is not None` on `T | None`).
2. **Runtime layouts** (native only): `TyTcpListener { fd: i32, local_addr: *mut u8 }`, `TyTcpStream { fd: i32, peer_addr: *mut u8 }`, `TyPoller { closed: u8, entries: *mut TyList, pollfds: *mut u8, pollfds_cap: i64 }` (all `ty_alloc`; `entries` is a traced `TyList` (`atomic = 0`) of `{ token: i64, events: i16, is_listener: u8, handle: *mut u8 }`; `pollfds` is a reusable `ty_alloc_atomic` `PollFd` scratch array), and `TyPollEvent { token: i64, readable: u8, writable: u8 }` (`ty_alloc_atomic`). Closed listeners/streams have `fd == -1`.
3. **Idempotent `close()` and auto-detachment**: `TcpListener.close()` and `TcpStream.close()` no-op if `fd < 0`; otherwise they set `fd = -1` and call `close(fd)` once (never retrying `EINTR`). Because `TyPoller.entries` holds traced pointers to handles rather than raw integer fds, `handle.fd = -1` immediately invalidates every matching `Poller` slot. `Poller` compacts out `fd < 0` slots before `poll(2)` in `wait()` and before lookup/duplicate checks in `register_listener`, `register`, and `modify`—preventing `POLLNVAL` spins and fd-reuse ABA bugs while keeping active handles GC-reachable. `Poller.close()` sets `closed = 1` and clears `entries` without closing registered sockets.
4. **Closed handles**: Fallible methods check `fd < 0` / `closed != 0` before any syscall and return `Err` (`other error`, kind `6`). `close()` and `unregister()` are no-ops.
5. **No Boehm GC finalizers**: Conservative scanning can pin dead handles via false pointers and runs on memory pressure rather than descriptor pressure, risking `EMFILE` under low `NOFILE` limits (256 macOS default, 1024 containers). Callers must call `close()` explicitly (§5 #1).

### 4.3 Virtual `std` table integration and compiler changes

`std.net` lives in the virtual `std` table (`crates/sema/src/stdlib.rs`), needing no source-level `std` loader.

- **Already present**: `StdItemKind::Type(OpaqueKind)`, `reject_opaque_ctor`, `check_opaque_method` → `hir::ExprKind::StdCall`, `StdItemKind::Fn(StdFn)`. On `master` (`08129fd`), `is_printable` (`types.rs:605`), `Repr` (`traits.rs:990`), and `protocols.rs:126` already match only `OpaqueKind::IoError`.
- **Changes**: (1) Add `TcpListener`, `TcpStream`, `Poller`, `PollEvent` to `OpaqueKind` (`types.rs:16`), update exhaustive matches (`types.rs`, `stdlib.rs`, `codegen`, `codegen-wasm`), and gate `compare_unsupported`'s `.message()` help (`exprs.rs:785-792`) to `OpaqueKind::IoError`. (2) Add `"std.net"` to `STD_MODULES`, 7 items (4 opaque types + 3 functions) to `STD_ITEMS` (`Targets::NativeOnly`), **22** new `StdFn` variants (`IoErrorWouldBlock`, 3 functions, 18 opaque methods: 3+6+6+3), and `check_opaque_method` arms (`NetStreamWrite` and `NetStreamWriteFrom` stay distinct `StdFn`s for HIR dumps and share one runtime symbol, §4.9 #2). (3) Reuse `RFC-0009` §4.4 #1 / `RFC-0010` §4.1 #2's `bytes | str` check for `write`/`write_from`. (4) Extend `codegen/src/emit/result.rs` (`std_call`, §4.9 #2), `codegen-wasm` `std_call`, and native-only diagnostic sites (§4.8 #2).
- **Why `Handler`/`serve<H>` stay out**: The virtual table cannot declare traits or generics (§6.1).

### 4.4 Buffer I/O and `bytes` interop (`RFC-0009`)

1. **`read_into(buf: bytes, max: int) -> Result<int, IoError>`**: Realizes `RFC-0009` §4.9 #5. Panics `read_into max must be positive` if `max <= 0` so `Ok(0)` uniquely means EOF (§5 #2, §6.8). Checks `fd >= 0` (closed → `Err` `other error`), checks `buf.len.checked_add(max)` (overflow → `panic: out of memory`), calls `ty_list_grow(buf, 1, 1, needed)`, and issues one non-blocking `read(fd, buf.data + buf.len, max)` (retrying `EINTR`): `n > 0` raises `buf.len += n` and returns `Ok(n)`; `n == 0` returns `Ok(0)`; `n < 0` leaves `buf.len` unchanged and returns `Err` (spare capacity stays unobservable). Steady-state reuse after `buf.clear()` allocates and copies nothing.
2. **`write(data)` & `write_from(data, start)`**: Unlike `RFC-0010` `std.io.write` (synchronous full write returning `None`), these issue **at most one** non-blocking write and return `Result<int, IoError>` with bytes accepted. `start` is a **byte offset** (`len(b)` / `s.byte_len()`, never a `str` code-point index); outside `[0, byte_len(data)]` panics `write_from start out of range`. Closed → `Err` `other error`; `start == byte_len(data)` → `Ok(0)` (no syscall); else one non-blocking write (`send(..., MSG_NOSIGNAL)` Linux, `write` macOS, retrying `EINTR`). Callers advance `off += written` and resume on `POLLOUT` without O(n) `bytes` slice copies.
3. **`bytes | str` parameters**: User annotations stay `T | None` only (`docs/DESIGN.md` §3.10). Per `RFC-0009` §4.4 #1 / `RFC-0010` §4.1 #2, `write`/`write_from` accept `bytes` (`data, len`) or `str` (`ptr + 16, byte_len`, zero copy) and report ``expected `bytes` or `str`, found `<T>` `` otherwise.
4. **`shutdown_write() -> Result<None, IoError>`**: Checks `fd >= 0` (closed → `Err` `other error`) and calls `shutdown(fd, SHUT_WR)` (FIN; read half stays open), returning `Ok(None)` or `Err` (`shutdown <peer_addr>: <reason>`). Because both Linux (`tcp_poll`) and macOS/BSD (`sowriteable` under `SS_CANTSENDMORE`) continuously assert `POLLOUT` after `SHUT_WR`, callers draining the read half afterward must call `poller.modify(token, True, False)` beforehand to avoid spinning (§4.10).

### 4.5 Non-blocking mode, `IoError`, `accept`/`EINTR`, and `SIGPIPE`

1. **`O_NONBLOCK | FD_CLOEXEC`**: Set on every socket before returning to Typhoon code (Linux: `SOCK_NONBLOCK | SOCK_CLOEXEC` and `accept4(2)`; macOS: `fcntl(F_SETFL, O_NONBLOCK)` + `fcntl(F_SETFD, FD_CLOEXEC)`).
2. **`IoError` kinds `7..=13` (strictly `std.net` only)**: Appends kinds `7..=13` to `RFC-0006` §4.5 #4 without modifying `1..=6`:

| Kind | `<reason>` | Scope and POSIX / runtime mapping |
|---|---|---|
| 1 | `not found` | `std.fs`/`std.io` unchanged; in `std.net`: unregistered token in `poller.modify` |
| 2 | `permission denied` | `std.fs`/`std.io` unchanged; in `std.net`: `EACCES`, `EPERM` |
| 3–5 | `is a directory`, `invalid UTF-8`, `not supported on this host` | *(unchanged)* |
| 6 | `other error` | `std.fs`/`std.io` unchanged; in `std.net`: other `errno`, closed handle, duplicate registration, `EADDRNOTAVAIL`, `EMFILE`/`ENFILE`/`ENOBUFS`/`ENOMEM` |
| 7 | `would block` | **`std.net` only**: `EAGAIN`, `EWOULDBLOCK` |
| 8 | `connection reset` | **`std.net` only**: `ECONNRESET`, `ECONNABORTED` |
| 9 | `broken pipe` | **`std.net` only**: `EPIPE` |
| 10 | `address in use` | **`std.net` only**: `EADDRINUSE` |
| 11 | `connection refused` | **`std.net` only**: `ECONNREFUSED` |
| 12 | `invalid address` | **`std.net` only**: malformed literal `ip:port` (pre-syscall) |
| 13 | `timed out` | **`std.net` only**: `ETIMEDOUT` or `net.connect` deadline expiry |

   Kinds `7..=13` (and the new `std.net` sources of kinds `1` and `6`) are produced **exclusively by `std.net`**. `std.fs` and `std.io` keep `RFC-0006` §4.5 #4 and `RFC-0010` §4.4 #3 / §4.8 #5 unchanged (e.g., `fs.write_text` on a closed FIFO remains `other error` on both backends). `crates/runtime/src/net.rs` uses its own `net_err_kind(errno)` mapper and does **not** touch `IoErrKind::from_io_error` (`io.rs:296`). Messages follow `RFC-0010` §4.11 (`<verb> <subject>: <reason>`), adding verbs `listen`, `accept`, `connect`, `shutdown`, `poll`, and `addr` (closed handles use subject `socket`). Only `e.would_block() -> bool` (`kind == 7`) is added (§6.3 Option E1).
3. **`accept` error semantics and `EINTR`**:
   - **`accept` transient absorption**: Inside `ty_net_listener_accept`, when `accept`/`accept4` fails with `EINTR`, `ECONNABORTED` (queued peer RST), or Linux's pending protocol errors documented in `accept(2)` (`ENETDOWN`, `EPROTO`, `ENOPROTOOPT`, `EHOSTDOWN`, `ENONET`, `EHOSTUNREACH`, `EOPNOTSUPP`, `ENETUNREACH`), the runtime discards that dead connection and loops to accept the next one, returning `Err` (`would block`) once the queue empties (`EAGAIN`/`EWOULDBLOCK`). Only `EMFILE`/`ENFILE`/`ENOBUFS`/`ENOMEM` or a closed listener return a non-`would_block` `Err` (`other error`).
   - **Recommended `EMFILE` recovery**: Because the listener stays readable while queued peers wait, log the error, call `poller.unregister(listener_token)`, serve/close active connections across a backoff `poller.wait(backoff_ms)`, then call `poller.register_listener(listener, listener_token)`.
   - **Other `EINTR` rules**: `read_into`, `write`, `write_from` retry internally. On `net.connect`, POSIX specifies that an interrupted `connect(2)` continues asynchronously (retrying `connect` yields `EALREADY`), so `EINTR` from `connect(2)` is treated identically to `EINPROGRESS` and enters the `poll(POLLOUT)` + `SO_ERROR` wait (retrying `poll(2)` on `EINTR` with remaining monotonic deadline). `poller.wait` does **not** retry `EINTR` (drains signal self-pipe and returns `Ok([])`). `close` **never** retries `EINTR`.
4. **`SIGPIPE`**: `RFC-0010` §4.4 #1 ignores `SIGPIPE` globally in `ty_rt_init`, turning closed-peer writes into `EPIPE` (`broken pipe`). Sockets also set `SO_NOSIGPIPE=1` (macOS) / `MSG_NOSIGNAL` (Linux) as defense-in-depth (including runtime unit tests).

### 4.6 Event loop (`Poller`) and `std.signal` self-pipe

1. **Multiplexer**: POSIX `poll(2)`. `PollFd` and `NFds` (`c_ulong` Linux, `c_uint` macOS)—currently local to `wait_for` (`blocking.rs:21-35`)—are hoisted to `pub(crate)` and shared with `net.rs`.
2. **Registration**: `register_listener` watches `POLLIN`; `register` watches `(POLLIN if readable) | (POLLOUT if writable)`. After pruning `fd < 0`, duplicate active `token` or handle `fd` returns `Err` (`poll poller: other error`, matching `epoll_ctl(EPOLL_CTL_ADD)`). `modify` updates stream flags (`not found` if absent/closed; `other error` if closed poller or listener token). `unregister` is idempotent.
3. **`wait(timeout_ms)` — level-triggered contract**:
   - **Level-triggered**: While a watched condition holds (unread bytes, writable buffer, queued peer, or hangup/error), every `wait` keeps reporting it until drained/resolved or modified/unregistered/closed. Partial reads (`read_into(buf, 4096)`) and returning `Ok([])` on signal wakes rely on this so ready events are never lost.
   - **Behavior**: Closed poller → `Err` (`other error`). Prunes `fd < 0`. `timeout_ms < 0` → `-1` (infinite); `0` → non-blocking; `> 0` → ms (clamped per call to `i32::MAX`, looping on monotonic deadline if larger). For `nfds == 0`, passes a non-null dummy pointer to `poll(dummy, 0, timeout)`.
   - `poll == 0` → `Ok([])`; `poll < 0` with `EINTR` → drain self-pipe (#4) and return `Ok([])`; other error → `Err` (`other error`).
   - `poll > 0`: if hidden slot 0 has `POLLIN`, drain self-pipe (#4) and return `Ok([])`. Otherwise return `list<PollEvent>` for every user slot with `revents != 0`: `is_readable = (revents & (POLLIN | POLLHUP | POLLERR | POLLNVAL)) != 0`, `is_writable = (revents & (POLLOUT | POLLHUP | POLLERR | POLLNVAL)) != 0` (both may be `True`).
   - **`(False, False)` caveat**: `poll(2)` always reports `POLLHUP`/`POLLERR` even with `events == 0`, spinning if ignored; call `unregister(token)` to pause a stream.
4. **Signal self-pipe (`RFC-0010` §4.5 #4)**: `crates/runtime` exposes internal `signal_wakeup_fd() -> Option<c_int>`. When `Some(rfd)`, `wait` puts `rfd` (`POLLIN`) at hidden slot 0, closing the race window before `poll(2)`. On wake (`POLLIN` on slot 0 or `EINTR`), `wait` drains `rfd` until `EAGAIN` before returning `Ok([])`, preventing 100% CPU spinning during the shutdown drain window (§3.3).

### 4.7 Addresses and socket options

1. **Literal `ip:port` only**: `listen` and `connect` parse `addr` via `std::str::parse::<std::net::SocketAddr>()` (IPv4 `"a.b.c.d:port"`, bracketed IPv6 `"[addr]:port"`). Hostnames (`"localhost:80"`), invalid ports, whitespace, and NUL bytes fail pre-syscall with `invalid address` (kind `12`). No DNS or NSS (§6.2).
2. **Default options**: `SO_REUSEADDR=1` and (for IPv6) `IPV6_V6ONLY=1` before `bind`; `backlog=128` in `listen`; `TCP_NODELAY=1` set explicitly on every `TcpStream` (`accept`/`connect`, preventing ~40 ms Nagle + delayed-ACK stalls); `SO_REUSEPORT` **off** (avoids masking `EADDRINUSE`).
3. **`net.connect(addr, timeout_ms)`**: Opens non-blocking `FD_CLOEXEC` socket with `TCP_NODELAY=1` (and `SO_NOSIGPIPE=1` on macOS) and calls `connect(2)`. Immediate success → `Ok(stream)`; immediate error other than `EINPROGRESS`/`EINTR` → close and return mapped `Err`. On `EINPROGRESS` or `EINTR` (§4.5 #3), waits in `poll(POLLOUT)` until ready or monotonic deadline (`timeout_ms < 0` waits without deadline): expiry closes and returns `timed out` (kind `13`); readiness checks `getsockopt(SOL_SOCKET, SO_ERROR)` (`0` → `Ok(stream)`, else close and return mapped `Err`).
4. **Cached addresses**: `listen` calls `getsockname(2)` once after `bind`, and `accept`/`connect` record the peer address once at creation, formatted via `SocketAddr::to_string()` (`"a.b.c.d:port"` / `"[rfc5952]:port"`). `local_addr()` and `peer_addr()` return the cached `str` while `fd >= 0` (zero syscalls; failing only when closed) and round-trip into `listen`/`connect`.

### 4.8 Native-only classification, wasm, and playground

1. **Recording and source attribution (`RFC-0007` §4.10 #1, `RFC-0010` §4.5 #6)**:
   - All `std.net` items are `Targets::NativeOnly`; `IoError.would_block` is `Targets::Both`.
   - Extend `hir::NativeOnlyUse` (`crates/sema/src/ffi.rs:121`) with `pub kind: NativeOnlyKind` (`ExternCall`, `StdVirtual`, compatible with additional future variants such as `StdSource`) and `pub source: String` — the extern block name for `ExternCall`, or the canonical standard module path (`"std.signal"`, `"std.net"`, and `"std.<mod>"` for `StdSource`), unaffected by `as` aliases.
   - Every `import std.net`, `import std.net as ...`, `import std.net.<Item>`, and every call to a `std.net` free function across all modules and function bodies (including uninstantiated generics, trait defaults, and unreachable functions) is recorded with `kind: StdVirtual`, `source: "std.net"`, sorted by `(module_index, span.start, span.end)` and deduplicated by `span`. (Forward note, not a dependency: when `RFC-0012` lands, its exemption suppressing internal uses inside `is_std && native_only` source `std` modules applies here unchanged.)
2. **Diagnostic selection and all updated call sites**:
   - Replace `native_only_diagnostic`'s pre-formatted `help: &str` (`crates/codegen-wasm/src/lib.rs:65`) with `NativeOnlyContext::Cli { entry: &str } | NativeOnlyContext::Playground`.
   - **Selection rule (including mixed programs)**: Headline, primary label, and help are always chosen from `program.native_only_uses[0]` (`first.kind`, `first.source`): e.g., a program importing `std.net` before `std.signal` (§3.3) gets `std.net`'s help; importing `std.signal` first gets `std.signal`'s.
     - Headline: `` `<display>` is only available on the native target``; secondary label on `first.entry_import`: `reached through this import`.
     - `ExternCall`: label `calls a C function`; CLI help ``C functions cannot run on WebAssembly; build a native binary with `typhoon build <entry>` ``; playground `the playground runs WebAssembly; use the command-line compiler to call C functions` (`RFC-0007`).
     - `StdVirtual` labels (aligned with `RFC-0012` §4.6 #4): `native-only standard library module` (module import), `native-only standard library item` (item import), or `calls a native-only standard library function` (call). Help by `source`:
       - `"std.signal"`: CLI ``signals cannot be delivered to a WebAssembly program; build a native binary with `typhoon build <entry>` ``; playground `the playground runs WebAssembly; use the command-line compiler to handle signals` (`RFC-0010` §4.5 #6).
       - `"std.net"`: CLI ``network sockets cannot be used in a WebAssembly program; build a native binary with `typhoon build <entry>` ``; playground `the playground runs WebAssembly; use the command-line compiler to use network sockets`.
     - Count note (`rest > 0`): `the program calls C functions at <rest> more place(s)` if every use is `ExternCall`; `the program uses native-only items at <rest> more place(s)` otherwise.
   - **Six hardcoded sites to update**:
     1. `crates/codegen-wasm/src/lib.rs:52, 57, 65-85`: `GENERIC_NATIVE_ONLY_HELP`, `default_native_only_help`, `native_only_diagnostic`.
     2. `crates/codegen-wasm/src/lib.rs:96-101`: `emit_program` fallback string from `(first.kind, first.source)`.
     3. `crates/codegen-wasm/src/emit/exprs.rs:455-464`: `reject_extern_call` + parallel native-only `StdCall` helper.
     4. `crates/codegen-wasm/src/emit/result.rs:348-376`: `std_call` (`IoErrorWouldBlock` inline; all 21 `std.net` `StdFn`s → `native_only_error` + `push_zero`).
     5. `crates/driver/src/program.rs:85-103`: remove `native_only_cli_help`; pass `NativeOnlyContext::Cli`.
     6. `crates/playground/src/lib.rs:43-44, 125, 289`: remove `PLAYGROUND_NATIVE_ONLY_HELP`; pass `NativeOnlyContext::Playground`.
   - **Division of labor (`RFC-0010` §4.5 #6–#7, `RFC-0012` §4.6)**: Whichever of `RFC-0010`, `RFC-0012` (Accepted, [#82](https://github.com/Kilerd/typhoon/pull/82)), and this RFC lands first adds `NativeOnlyKind`, `source`, `NativeOnlyContext`, and updates all six sites; each later one adds only its own variant or `source` arm. Golden directive: `# wasm: error only available on the native target`.
3. **`@link` and parity**: `RFC-0007` §4.4 #6 (`crates/driver/src/link.rs:53`) is preserved unchanged (this RFC does not revise `RFC-0007`). Under `RFC-0007` §4.10 #6, `std.net` programs are rejected on wasm; all other programs keep `RFC-0006` §4.11 / `RFC-0010` §4.14 parity.

### 4.9 Runtime ABI, zero-diff invariant, and costs

1. **Inline `IoError.would_block`**: `TyIoError` (`io.rs:308`) puts `kind: i64` at offset `0` on both targets (`const _: () = assert!(std::mem::offset_of!(TyIoError, kind) == 0);`). `codegen` lowers `IoErrorWouldBlock` in 2 instructions (`load i64` + `icmp eq ..., 7`), and `codegen-wasm` in 3 instructions (`i64.load offset=0`, `i64.const 7`, `i64.eq`). The predicate allocates nothing and adds **zero exports** to `typhoon_rt.wasm`.
2. **Native-only runtime ABI (`crates/runtime/src/net.rs`)**: Entirely `#[cfg(not(target_arch = "wasm32"))]`. Uses only `std::net::SocketAddr` and ~110 lines of `#[cfg(unix)] extern "C"`—**zero new crates**. Fallible payload calls use `*out` (`null` on `Ok`, `TyIoError*` on `Err`); `Result<None, IoError>` calls omit `out`; `bytes | str` passes `(data_ptr: ptr, len: i64)`; `bool` uses `i8`:

| Symbol | Signature | Behavior |
|---|---|---|
| `ty_net_listen` | `(addr: ptr, out: ptr) -> ptr` | Bind/listen; `*out` = `TyTcpListener*`. |
| `ty_net_connect` | `(addr: ptr, timeout_ms: i64, out: ptr) -> ptr` | Connect + timeout; `*out` = `TyTcpStream*`. |
| `ty_net_listener_accept` | `(ln: ptr, out: ptr) -> ptr` | Non-blocking accept (§4.5 #3); `*out` = `TyTcpStream*`. |
| `ty_net_listener_local_addr` | `(ln: ptr, out: ptr) -> ptr` | Cached `str` to `*out` if open. |
| `ty_net_listener_close` | `(ln: ptr) -> void` | Idempotent close (`fd = -1`). |
| `ty_net_stream_read_into` | `(s: ptr, buf: ptr, max: i64, out: ptr) -> ptr` | Panic `max <= 0`; grow/read; `*out` = `i64` (`0` EOF). |
| `ty_net_stream_write_from` | `(s: ptr, data: ptr, len: i64, start: i64, out: ptr) -> ptr` | Shared by `NetStreamWrite` (`start=0`) & `NetStreamWriteFrom`; `*out` = `i64`. |
| `ty_net_stream_shutdown_write` | `(s: ptr) -> ptr` | `shutdown(fd, SHUT_WR)` → `null` or `TyIoError*`. |
| `ty_net_stream_peer_addr` | `(s: ptr, out: ptr) -> ptr` | Cached `str` to `*out` if open. |
| `ty_net_stream_close` | `(s: ptr) -> void` | Idempotent close (`fd = -1`). |
| `ty_net_poller_new` | `(out: ptr) -> ptr` | Allocate `TyPoller`; `*out` = `TyPoller*`. |
| `ty_net_poller_register_listener` | `(p: ptr, ln: ptr, token: i64) -> ptr` | Register listener (`POLLIN`) → `null` or `TyIoError*`. |
| `ty_net_poller_register` | `(p: ptr, s: ptr, token: i64, r: i8, w: i8) -> ptr` | Register stream → `null` or `TyIoError*`. |
| `ty_net_poller_modify` | `(p: ptr, token: i64, r: i8, w: i8) -> ptr` | Update mask → `null` or `TyIoError*`. |
| `ty_net_poller_unregister` | `(p: ptr, token: i64) -> void` | Idempotent removal. |
| `ty_net_poller_wait` | `(p: ptr, timeout_ms: i64, out: ptr) -> ptr` | `poll(2)` + signal drain (§4.6); `*out` = `TyList*` of `TyPollEvent*`. |
| `ty_net_poller_close` | `(p: ptr) -> void` | Idempotent close; clear `entries`. |
| `ty_net_event_{token,is_readable,is_writable}` | `(ev: ptr) -> i64` / `i8` / `i8` | Read `TyPollEvent` fields (or inline). |

   `codegen/src/emit/result.rs` (`std_call`) extends `fallible_result` (`result.rs:424`) from `"ptr"`-only to support `i64` `out` slots, slot-less `Result<None, IoError>`, `i64`/`i8` args, and `void`/`i64`/`i8` returns. `codegen-wasm`'s `std_call` lowers `IoErrorWouldBlock` inline and routes all 21 `std.net` `StdFn`s to the native-only rejection arm (§4.8 #2).
3. **Zero-diff invariant**:
   - Programs not using `std.net` or `would_block` emit **byte-identical LLVM IR** and **byte-identical user wasm** (zero diff in IR/WAT snapshots: lazy `declare`s, unchanged `@main`/`_start`, zero new `codegen-wasm/src/rt.rs` variants).
   - **`typhoon_rt.wasm`**: Adds **+0 B**, with **unchanged export table and unchanged function bodies** (checked in CI, §4.11 #5). Because Rust's `std`-based `wasm32` build embeds panic `Location` line numbers, line shifts in `io.rs`/`lib.rs` can alter data-segment bytes even with zero wasm code changes; full byte-for-byte identity is verified during implementation (§7).
4. **Single binary & expected costs** (measured at implementation, §7):
   - **Dynamic libs**: Zero added—POSIX symbols live in `libc.so.6` / `/usr/lib/libSystem.B.dylib` (`deps.rs:129`; `bench/compile_time.py`).
   - **Compile time & size**: ~0 ms compile-time delta (`bench/compile_time.py --check` unchanged); estimated +10–30 KB in `libtyphoon_runtime.a` and native binaries (no unused-section stripping yet).
   - **Runtime**: Expected ~15–35 µs CPU per `/healthz` (vs. 333 µs budget at 3,000 rps) and zero-copy 50 KB static responses in `ty_alloc_atomic`. While `would_block()` itself allocates nothing, each `EAGAIN` on `accept`/`read_into`/`write_from` allocates a `TyIoError` and formatted message `str` (if profiling shows GC churn, the runtime can transparently cache a pre-built `would block` `TyIoError` per handle).

### 4.10 Alignment with `H2` / `H3` web backend requirements

| `docs/DESIGN.md` §8 (`H2`/`H3`) | Supporting APIs & pattern | Verification |
|---|---|---|
| Single-thread `poll` loop as library; scaling via distinct ports + reverse proxy or container replicas; TLS at reverse proxy | `listen`, `Poller`, `PollEvent`, `TcpStream` | Library-only; no language concurrency changes. |
| Slow-client isolation & 30 s idle timeout; reliable 400 / 431 (>8 KiB headers) | `read_into` + `would_block()`, `wait(timeout_ms)` + `monotonic_ns()`, `modify`, `shutdown_write()`, `close()`. **400/431**: closing with unread request bytes triggers TCP RST; write full response → `poller.modify(t, True, False)` (avoiding post-`SHUT_WR` `POLLOUT` spin, §4.4 #4) → `shutdown_write()` (FIN) → drain via `read_into` until `Ok(0)` or timeout → `close()`. | `driver/tests/net.rs` + `H2` HTTP tests. |
| Single-core load (50 conc. × 30 s: `/healthz` ≥ 3,000 rps p99 ≤ 20 ms, 50 KB ≥ 1,000 rps p99 ≤ 50 ms, 0 err) & 1 h × 50 rps soak (RSS ≤ 64 MB; 500 idle p99) | `TCP_NODELAY=1`, `backlog=128`, reusable `bytes` (`ty_alloc_atomic`), `write_from`, inline `would_block()`, 501 `pollfd`s ≈ 4 KB | Empirical `H2`/`H3` 1-CPU container benchmark & cgroup RSS sampling. |
| Distroless ≤ 40 MB; ready ≤ 1 s; `SIGTERM` exits ≤ 2 s, status 0 | Single binary, `wait` + `std.signal` self-pipe wakeup/drain, `listener.close()`, `connect` | `driver/tests/net.rs` `SIGTERM` + `H3` container tests. |

### 4.11 Testing strategy and Linux/macOS differences

All tests bind `"127.0.0.1:0"` + `local_addr()` and enforce a hard ≤ 5 s timeout killing spawned children on failure.

1. **Golden tests (`tests/run/`, `tests/fail/`)**: New cases carry `CURRENT_MILESTONE` (`crates/driver/tests/golden.rs`) when the PR lands (or raise it in the same PR), and CI asserts **`0 ignored`** (`RFC-0008` §4.11, `RFC-0010` §4.15 #9).
   - **Migrations**: Migrate `tests/fail/module_std/main.ty` (L5, L9) and `tests/fail/std_import_unknown_module.ty` (L3, L9) from `std.net` to `std.os`, updating listed-module assertions to include `std.net`.
   - **`tests/run/` (`# wasm: error only available on the native target`)**: §3.1 loopback round trip (`shutdown_write()` + EOF); `write_from` non-zero offsets (`bytes`/`str`, `start == byte_len`); `local_addr()`/`peer_addr()`; closed-handle errors & `modify` missing token; unreachable/uninstantiated `std.net` directory case; mixed `std.net` + `std.signal` first-use help; panics (`# exit: 101`, `# stderr-exact:`) for `read_into(buf, 0/-1)` and `write_from(b"hi", -1/3)`.
   - **`tests/run/` (portable)**: `IoError.would_block()` returning `False` on `fs.read_text("missing.txt")` on native and `wasmtime`.
   - **`tests/fail/`**: Constructing opaque types; `TcpStream == TcpStream` (no `.message()` help); `impl net.TcpStream`; `write(1)`/`write_from(1, 0)`; unused `Result` on fallible calls (incl. `shutdown_write()`); unknown methods on each opaque type.
2. **Driver tests (`crates/driver/tests/net.rs`)**: Slow client + idle timeout; chunked partial reads & multi-MB partial writes (`would_block` + `POLLOUT` + `write_from`); `shutdown_write()` half-close with unread peer bytes (no RST); `SO_LINGER` RST (`connection reset`/`broken pipe`, no `SIGPIPE`); `EMFILE` backoff (child with lowered `RLIMIT_NOFILE`: no CPU spin, ≤ 1 pause log per 100 ms, resumes accepting after fds close); `connect` `connection refused`/`invalid address`/`timed out`; `SIGTERM` waking blocked `wait(-1)` with in-flight response draining without spinning and exiting 0 in ≤ 2 s; IPv6 `[::1]:0` (if available); `check_binary_deps`; playground `std.net` help tests.
3. **Runtime unit tests (`crates/runtime`)**: Address parsing/formatting, `net_err_kind` (`7..=13`) isolation from `from_io_error`, `TyIoError.kind` offset-0 assert, `Poller` pruning/duplicates, `accept` absorption, `EINTR` paths.
4. **Linux vs. macOS differences** (verified on both CI OSes):

| Area | Linux | macOS | Normalization |
|---|---|---|---|
| `poll(2)` `nfds_t` | `c_ulong` | `c_uint` | Shared `pub(crate) type NFds` (`blocking.rs`). |
| `sockaddr_in` / `in6` | `sin_family: u16` | `sin_len: u8`, `sin_family: u8` | Platform `#[cfg]` `#[repr(C)]` structs. |
| Socket/`fcntl` constants | Linux (`SOL_SOCKET=1`, `SO_REUSEADDR=2`, `O_NONBLOCK=0x800`, …) | Darwin (`0xffff`, `4`, `4`, …) | `#[cfg(target_os)]` constants (`SOL_SOCKET`, `SO_REUSEADDR`, `SO_ERROR`, `AF_INET6`, `IPV6_V6ONLY`, `O_NONBLOCK`, `TCP_NODELAY`). |
| Non-blocking/`CLOEXEC` & `accept` | Atomic `SOCK_NONBLOCK\|CLOEXEC`, `accept4`; `accept` drops `O_NONBLOCK` | `socket`/`accept` + `fcntl` (non-atomic `CLOEXEC` if FFI threads); `accept` inherits `O_NONBLOCK` | Helpers set both flags explicitly. |
| `accept` errors | Pending protocol errors (`ENETDOWN`…`ENETUNREACH`, §4.5 #3) | Queued peer RST → `ECONNABORTED` *(Amended: on Darwin 25 XNU, `accept(2)` returns a valid fd for a queued peer-RST connection and subsequent `setsockopt(SO_NOSIGPIPE)`/`TCP_NODELAY` fails with `EINVAL` in `sosetoptlock`; the runtime runs post-accept `fcntl`/`setsockopt(SO_NOSIGPIPE)` inside `accept_loop_with`, treats `EINVAL`/`ECONNRESET` as transient by dropping the fd and looping, and absorbs dead connections before returning.)* | Absorbed in runtime (§4.5 #3); only `EMFILE`/`ENFILE`/`ENOBUFS`/`ENOMEM` or closed → `Err`. |
| `SO_REUSEADDR` | Rejects specific + wildcard on same port | Allows specific + wildcard on same port | Documented; tests bind `127.0.0.1:0`. |
| Per-socket `SIGPIPE` | `send(..., MSG_NOSIGNAL)` | `setsockopt(SO_NOSIGPIPE, 1)` | Layered over `RFC-0010` `SIG_IGN`. |
| `errno` numbers | `EAGAIN=11`, `EINPROGRESS=115`, `ECONNREFUSED=111` | `35`, `36`, `61` | `#[cfg]` constants / `Error::kind()`. |
| Non-blocking `connect` | Often immediate `ECONNREFUSED` | `EINPROGRESS` → `poll` → `SO_ERROR` | Both yield kind `11` (`connection refused`). |
| `POLLHUP`/`POLLERR` | Varies on EOF/RST | Varies on EOF/RST | Folded into `is_readable()` and `is_writable()`. |
| IPv6 & `NOFILE` | `IPV6_V6ONLY=0`, `NOFILE` 1024+ | Platform-dependent, `NOFILE` 256 | Explicit `IPV6_V6ONLY=1`; explicit `close()`. |

5. **CI gate**: `fmt`, `clippy`, unit tests, native + `wasmtime` golden suites (`0 ignored`), `driver/tests/net.rs` on Linux and macOS, zero diff on existing IR/WAT snapshots, `typhoon_rt.wasm` +0 B with unchanged export table and function bodies, `web/build.sh`, and `bench/compile_time.py --check`.

### 4.12 Relationships to other RFCs and evolution

- **`RFC-0006`–`0011`**: Extends `RFC-0006` virtual table, `OpaqueKind`, and `IoError` (`7..=13` for `std.net` only); reuses `RFC-0007` native-only, `@link` (unchanged), and dependency allowlist; uses `RFC-0009` `bytes` ABI and `bytes | str`; builds on `RFC-0010` `SIGPIPE`, verbs, `std.signal` self-pipe, `monotonic_ns()`; examples use `RFC-0011` `+=`. Independent of `RFC-0008` (`e.kind()` is additive after `enum` + `@non_exhaustive`, preserving `message()`/`would_block()`; `PollEvent` keeps independent booleans).
- **`RFC-0012` (Accepted, [#82](https://github.com/Kilerd/typhoon/pull/82))**: Not a dependency (`std.net` is virtual); once `RFC-0012` is implemented, source `std` modules can import `std.net` directly.
- **A later RFC (`std.http` / `std.json`)**: Builds on §4.1 for HTTP/1.1 framing, static files, `Handler`, and `serve<H>`.
- **Future `epoll`/`kqueue` and `M6` concurrency**: Upgrading `Poller` to `epoll`/`kqueue` changes zero signatures **provided it preserves §4.6 #3's level-triggered contract** (never `EPOLLET`/`EV_CLEAR`). `Poller` holds no global poller table or `last_error` (`RFC-0007` §4.9 #2), allowing per-thread `Poller`s in `M6`, except that `RFC-0010`'s `std.signal` self-pipe is process-wide—once one `Poller` drains its wake byte, other threads' `Poller`s are not woken by it (multi-threaded shutdown in `M6` will use a per-poller waker or coordinator thread).

### 4.13 Documentation updates upon acceptance

Update `docs/DESIGN.md` §4.1 and §4.6 (`std.net` and `IoError.would_block`), §6.2.1 (`std.net` native-only), and §8 (link `RFC-0013` in `H2`), and cross-reference `RFC-0006` §4.1 #4 and §4.5 #4.

### 4.14 Future possibilities

All additive: `epoll`/`kqueue` internals for `Poller` (§4.12); `net.listen_with` (`backlog`, `SO_REUSEPORT`), `stream.set_nodelay`; `net.resolve(host)` DNS API; `UdpSocket` and Unix domain sockets; per-poller `Waker` for `M6`; `IoError.kind() -> IoErrorKind`.

## 5. Drawbacks

1. **Manual `close()` & fd leaks**: No GC finalizers (§4.2 #5); forgetting `close()` leaks fds until exit or `EMFILE` (256 macOS default).
2. **`read_into(buf, max <= 0)` panics**: Unguarded `LIMIT - len(buf)` when full exits a single-process server (§4.4 #1, §6.8).
3. **O(n) `poll(2)` scaling**: Negligible at 50–500 fds (~4 KB), but 10,000+ idle fds will motivate `epoll`/`kqueue` (§4.14).
4. **Raw loop boilerplate**: Raw TCP servers write ~40 lines until a later RFC adds `std.http` (§3.2–§3.3).
5. **No DNS, TLS, UDP, or Unix sockets in v1**: Literal `ip:port` only; TLS at reverse proxy.
6. **Reduced differential coverage**: `std.net` golden cases run natively and check wasm rejection only.
7. **Native binary size**: Links `net.rs` (~10–30 KB est.) until unused-section stripping is enabled.

## 6. Alternatives

§6.1–§6.3 record the primary design axes; §6.4–§6.8 record supporting choices. Chosen options are marked *(Chosen)*.

### 6.1 API layering *(Chosen)*
- **A1 *(Chosen)*: Low-level TCP + pull `Poller` in `std.net`; `Handler` + `serve<H>` in a later RFC**. Works in virtual `std` with no language changes or source-`std` dependency; gives HTTP full control over timeouts, framing, partial writes, and shutdown. Trade-off: manual loop for raw TCP (§5 #4).
- **A2: `TcpHandler` + `serve<H>` in `std.net`**. Forces source-`std` dependency and mixes framing into raw TCP.

### 6.2 Client `net.connect` scope *(Chosen)*
- **C1 *(Chosen)*: Literal `net.connect(addr, timeout_ms)`, no DNS**. Enables `tests/run/` loopback tests and container health checks without blocking `getaddrinfo` or glibc NSS loading. Trade-off: no hostnames in v1.
- **C2: Server-only**. Prevents self-contained `tests/run/` loopback cases.
- **C3: `connect` + blocking `getaddrinfo`**. Stalls the event loop and pulls dynamic `libnss_*` into distroless images.

### 6.3 `IoError` predicates *(Chosen)*
- **E1 *(Chosen)*: Kinds `7..=13` (`std.net` only) + `e.would_block() -> bool`**. Supplies the hot-path predicate without duplicating future `e.kind()`. Trade-off: other network errors use `e.message()` until enums land.
- **E2: Per-kind `is_*()` methods**. Six permanent methods superseded by `e.kind()`.

### 6.4 Handle and event representation *(Chosen)*
- **H1 *(Chosen)*: Four `Type::Opaque(OpaqueKind)` types** (§4.2). Prevents fd mix-ups and ABA bugs without source `std`; extensible `PollEvent` methods.
- **H2: Raw `int` fds**. Untyped; fd reuse corrupts `Poller`.
- **H3: Ordinary `struct`s**. Exposes fields or requires source `std`.
- **H4: `tuple<int, bool, bool>` for `PollEvent`**. Saves one `ty_alloc_atomic` per event, but forces positional unpacking and cannot add fields compatibly.

### 6.5 Multiplexer backend *(Chosen)*
- **P1 *(Chosen)*: POSIX `poll(2)` behind `Poller`** (§4.6). Portable across Linux/macOS CI (~4 KB for 501 fds); drop-in upgradable to `epoll`/`kqueue` (§4.12).
- **P2: `epoll` + `kqueue` now**. Two kernel state machines, unnecessary at 50–500 connections.

### 6.6 Resource release *(Chosen)*
- **R1 *(Chosen)*: Explicit idempotent `close()` with auto-detachment; no finalizers** (§4.2). Deterministic under macOS's 256-fd limit.
- **R2: `GC_register_finalizer`**. Unreliable under conservative scanning; risks `EMFILE`.

### 6.7 Runtime integration and socket layer *(Chosen)*
- **I1 *(Chosen)*: Virtual `std` table + `extern "C"` POSIX sockets in `crates/runtime`**. Supports `bytes`, `bytes | str`, `Result`, `list<PollEvent>`, and opaque methods with zero new crates, plus pre-bind `IPV6_V6ONLY=1`, `backlog=128`, atomic `accept4`, `poll(2)`, and `std.signal`'s self-pipe.
- **I2: Rust `std::net` + `set_nonblocking(true)`**. Zero new crates and no manual `sockaddr`/constants, but cannot set pre-bind `IPV6_V6ONLY=1`, custom `backlog`, or atomic `accept4`, and still needs `extern "C"` for `poll(2)` and the signal pipe.
- **I3: Typhoon `extern` blocks over C shims**. Blocked by `RFC-0007` FFI v1 type limits and needs source `std`.

### 6.8 `read_into(buf, max <= 0)` behavior *(Chosen)*
- **B1 *(Chosen)*: Panic (`read_into max must be positive`)** (§4.4 #1). Keeps `Ok(0)` unambiguous as EOF (`docs/DESIGN.md` §4.3). Trade-off: unguarded `LIMIT - len(buf)` crashes the process (§5 #2).
- **B2: Return `Ok(0)`**. Conflates 0-byte requests with peer EOF.
- **B3: Return `Err(IoError)`**. Forces error handling on a caller bug and is indistinguishable from socket errors under E1.

## 7. Unresolved questions

None. Options A1, C1, and E1 were settled during scoping and accepted on 2026-12-13 (see §8; trade-offs in §6).

**To verify during implementation.** The implementation PR (and `H2`/`H3` benchmarks) will report these items; any finding contradicting this RFC reopens the corresponding detail:

1. **`RFC-0009` / `RFC-0010` hooks**: Final signatures for `ty_list_grow`, verb-parameterized `io_error_new`, and `signal_wakeup_fd()` once merged.
2. **Linux & macOS socket/`poll(2)`**: (a) `accept` transient absorption (Linux protocol errors, macOS `ECONNABORTED`) & `EMFILE`; (b) `POLLHUP`/`POLLERR` on EOF/RST & `shutdown_write()` draining; (c) immediate vs. `EINPROGRESS`+`SO_ERROR` `ECONNREFUSED` in `connect`; (d) `poll(dummy, 0, timeout_ms)` on macOS; (e) `SO_NOSIGPIPE`/`TCP_NODELAY` across `accept` & explicit `setsockopt`; (f) zero lost wakeups & zero spinning under `SA_RESTART` with `std.signal` self-pipe; (g) single-process loopback `listen` + `connect`.
3. **`typhoon_rt.wasm` byte-identity, sizes, compile-time, & load/soak**: Before/after sizes of `libtyphoon_runtime.a`, `typhoon_rt.wasm` (+0 B, unchanged exports/bodies, and whether keeping `net.rs` separate + appending `io.rs`/`lib.rs` edits after wasm code preserves byte-identity), hello-world, `bench/compile_time.py --check`. In `H2`/`H3`: 1-CPU 50-conc. rps/p99, 500 idle keep-alive p99, `EAGAIN` `TyIoError` allocation cost, 1 h × 50 rps soak RSS (tuning `GC_set_free_space_divisor` if needed).

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | 2026-12-13 |
| **Status** | Accepted |
| **Outcome** | Accepted with Options **A1** (low-level TCP + pull `Poller` in virtual `std.net`), **C1** (literal `net.connect`, no DNS), and **E1** (`std.net`-scoped `IoError` kinds `7..=13` + `would_block()` only), plus transient `accept` error absorption (§4.5 #3), level-triggered `wait` (§4.6 #3), v1 `shutdown_write()` (§4.4 #4, §4.10), unchanged `RFC-0007` `@link` activation (§4.8 #3), and +0 B / unchanged exports & bodies for `typhoon_rt.wasm` (§4.9 #3). |
| **Decision rationale** | Approved by the maintainer on 2026-12-13: keeping `std.net` low-level in the virtual `std` table avoids language concurrency changes and source-`std` coupling while meeting all `H2`/`H3` HTTP server needs (`shutdown_write()` for 400/431 draining, `EMFILE` backoff, signal-safe polling). Items under *To verify during implementation* (§7) remain open for implementation measurement; any contradicting finding reopens the corresponding detail. |
