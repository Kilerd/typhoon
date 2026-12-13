# RFC-0014: Source-Written Standard Libraries: `std.json` and `std.http`

- **RFC Number**: 0014
- **Title**: Source-Written Standard Libraries: `std.json` and `std.http`
- **Status**: Draft
- **Start Date**: 2026-12-13
- **Decision Date**: Pending
- **Depends on**: RFC-0001 (Accepted, [#55](https://github.com/Kilerd/typhoon/pull/55)), RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59)), RFC-0005 (Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60)), RFC-0006 (Accepted, [#69](https://github.com/Kilerd/typhoon/pull/69)), RFC-0009 (Accepted, [#74](https://github.com/Kilerd/typhoon/pull/74)), RFC-0010 (Accepted, [#75](https://github.com/Kilerd/typhoon/pull/75)), RFC-0011 (Accepted, [#78](https://github.com/Kilerd/typhoon/pull/78)), RFC-0012 (Draft, [#82](https://github.com/Kilerd/typhoon/pull/82)), RFC-0013 (Draft, [#84](https://github.com/Kilerd/typhoon/pull/84))
- **Related**: RFC-0007 (C Foreign Function Interface, Accepted, [#70](https://github.com/Kilerd/typhoon/pull/70)), RFC-0008 (Enums and Pattern Matching, Accepted, [#72](https://github.com/Kilerd/typhoon/pull/72))
- **Implementation Order**: After `H1` (`RFC-0009`–`0011`) and `H2` prerequisites `RFC-0012` (source `std` modules) and `RFC-0013` (`std.net`). `std.json` and `std.http.proto` depend only on `RFC-0009` and `RFC-0012`; `std.http` adds `RFC-0010`, `RFC-0011`, and `RFC-0013`. Independent of `RFC-0008` (`enum`/`match`, `B1`). Milestone `H2` (`docs/DESIGN.md` §8), feeding into `H3`.
- **Tracking**: [#85](https://github.com/Kilerd/typhoon/pull/85)

## 1. Summary

This RFC defines Typhoon's first three source-written standard library modules (`RFC-0012`) under `crates/std-sources/std/`:

1. **`std.json` (`Targets::Both`)**: Write-only streaming RFC 8259 JSON encoder (`JsonWriter` and `json.quote`), with no value tree and no parser (§4.2, §6.1); byte-identical compact UTF-8 output on native and WebAssembly.
2. **`std.http.proto` (`Targets::Both`)**: Portable HTTP/1.1 framing, static path validation, and MIME table (`Request`, `Response`, `ParseError`, `ParsedRequest`, `parse_request`, `format_response`, `resolve_static_path`, `mime_type`, `reason_phrase`)—covering 8 KiB header limits (`431`), malformed framing (`400`), body caps (`413`), unsupported `Transfer-Encoding` (`501`), keep-alive, `HEAD`, percent-decoding + traversal prevention, and `.wasm` -> `application/wasm` (§4.3).
3. **`std.http` (`Targets::NativeOnly`)**: Single-threaded non-blocking HTTP/1.1 server built on `RFC-0013` `std.net` (`Handler` trait, monomorphized `serve`/`serve_with`/`serve_listener`, `ServerConfig`, `serve_static`), providing slow-client isolation, 30 s idle timeouts, `EMFILE` backoff, reliable 400/413/431/501/505 delivery via `shutdown_write()`, `SIGTERM`/`SIGINT` graceful shutdown via `std.signal`, and stderr access logging (§4.4).
4. **Zero runtime/ABI changes**: Pure Typhoon source with zero `extern` blocks, zero new `libtyphoon_runtime.a` or `typhoon_rt.wasm` exports, and byte-identical IR/wasm for programs not importing these modules (§4.6).
5. **One open question (§7)**: How `JsonWriter.float()` / `field_float()` handles `NaN` and `±inf` (recommended: return `Result<None, str>`).

## 2. Motivation

Milestones `H2`/`H3` (`docs/DESIGN.md` §8) require Typhoon to serve a web backend—static playground assets (including `.wasm`), `/healthz`, and read-only JSON endpoints (`/api/examples`, `/api/examples/<name>`, `/api/version`)—in a ≤ 40 MB distroless container behind a TLS-terminating reverse proxy.

`RFC-0009`–`0013` supply `bytes`, file/signal/time/stderr primitives, embedded source `std` modules, and non-blocking `std.net` sockets. Writing `std.json`, `std.http.proto`, and `std.http` in Typhoon source avoids duplicating struct/trait/generic logic in `sema` and `crates/runtime`, keeps portable logic (`std.json`, `std.http.proto`) testable on both backends and usable in the browser playground while isolating `std.net`/`std.signal` in `std.http` (`Targets::NativeOnly`), and works today without `enum`/`match` (`B1`), closures, trait objects, or language-level concurrency (`M6`).

| Goal | Design consequence |
|---|---|
| Python-like readability | Direct `JsonWriter` (`field_str`/`field_int`), `Response.text`/`json`/`bytes`, `http.serve(addr, site)?`. |
| Rust-like strong typing | Typed `Request`, `Response`, `ParseError`, `Result<ParsedRequest \| None, ParseError>`, `H: Handler`. |
| `struct`, not `class` | Handler state lives in a user `struct` implementing `http.Handler`; no closures or trait objects. |
| Single binary & fast builds | Embedded via `RFC-0012` `include_str!`; on-demand parsing; zero runtime/host ABI additions. |
| Performance close to Go | Monomorphized `serve<H>`, reusable `bytes` buffers, optimistic first `write_from`, O(n) JSON escaping. |
| Two backends, one behavior | `std.json` and `std.http.proto` match byte-for-byte on native/wasm; `std.http` fails at compile time on wasm. |

## 3. Guide-level explanation

Examples use `RFC-0001`–`0013` syntax (`let`/`let mut`, `is Ok`/`is Err`/`is None` narrowing, `tuple<A, B>` types, no `match`/`enum`, no `list`/`bytes` `+=`, and explicit `std.http.proto` imports since `RFC-0005` forbids `pub import`).

### 3.1 Deterministic JSON with `std.json`

`std.json` is `Targets::Both` and runs identically natively, under `wasmtime`, and in the playground:

```typhoon
import std.json

fn build_payload() -> Result<str, str> {
    let w = json.JsonWriter.new()
    w.begin_object()
    w.field_str("name", "typhoon")
    w.field_int("major", 0)
    w.field_bool("ready", True)
    w.field_null("note")
    w.field_float("ratio", 1.5)?
    w.key("tags")
    w.begin_array()
    w.str("a\"b\\c\n\t\x01")
    w.str("café")
    w.int(-42)
    w.float(1.0)?
    w.bool(False)
    w.null()
    w.end_array()
    w.end_object()
    return Ok(w.to_str())
}

fn main() -> Result<None, str> {
    print(build_payload()?)
    print(json.quote("hi\r\n\"\\"))
    let w = json.JsonWriter.new()
    let bad = w.float(0.0 / 0.0)
    w.int(7)
    print(bad.is_err(), w.to_str())
    return Ok(None)
}
```

Expected output (byte-identical on native and WebAssembly):

```text
{"name":"typhoon","major":0,"ready":true,"note":null,"ratio":1.5,"tags":["a\"b\\c\n\t\u0001","café",-42,1.0,false,null]}
"hi\r\n\"\\"
True 7
```

Control bytes (`0x00`–`0x1F`), `"`, and `\` follow RFC 8259; valid non-ASCII UTF-8 passes through unchanged; finite floats keep `print`'s shortest round-trip format; and `NaN`/`±inf` return `Err` without mutating the writer (§4.2, §7).

### 3.2 Complete website backend (`std.http` + `std.json`)

Serves static playground assets (including `.wasm`), `/healthz`, `/api/version`, `/api/examples`, and `/api/examples/<name>`, with `405` + `Allow`, `404`, stderr access logging, 30 s idle timeouts, and graceful `SIGTERM` shutdown:

```typhoon
import std.env
import std.fs
import std.http
import std.http.proto
import std.http.proto.Request
import std.http.proto.Response
import std.io
import std.json

struct Site {
    web_dir: str
    examples_dir: str
    version: str
    static_cache: dict<str, bytes>
}

fn is_safe_name(name: str) -> bool {
    if len(name) == 0 { return False }
    for b in name.encode() {
        let ok = (
            ord("a") <= b <= ord("z")
            or ord("A") <= b <= ord("Z")
            or ord("0") <= b <= ord("9")
            or b == ord("_")
            or b == ord("-")
        )
        if not ok { return False }
    }
    return True
}

impl Site {
    fn version_json(self) -> Response {
        let w = json.JsonWriter.new()
        w.begin_object()
        w.field_str("version", self.version)
        w.end_object()
        return Response.json(200, w.to_str())
    }

    fn examples_list_json(self) -> Response {
        let entries = fs.list_dir(self.examples_dir)
        if entries is Err { return Response.text(500, "failed to list examples") }
        let w = json.JsonWriter.new()
        w.begin_object()
        w.key("examples")
        w.begin_array()
        for entry in entries {
            if entry.endswith(".ty") { w.str(entry[:-3]) }
        }
        w.end_array()
        w.end_object()
        return Response.json(200, w.to_str())
    }

    fn example_detail_json(self, name: str) -> Response {
        if not is_safe_name(name) { return Response.text(404, "not found") }
        let raw = fs.read_text(f"{self.examples_dir}/{name}.ty")
        if raw is Err { return Response.text(404, "not found") }
        let w = json.JsonWriter.new()
        w.begin_object()
        w.field_str("name", name)
        w.field_str("source", raw)
        w.end_object()
        return Response.json(200, w.to_str())
    }

    fn cached_static(self, req_path: str) -> Response {
        let rel = proto.resolve_static_path(req_path)
        if rel is Err { return Response.text(rel.status, rel.message) }
        let hit = self.static_cache.get(rel)
        if hit is not None { return Response.bytes(200, proto.mime_type(rel), hit) }
        let resp = http.serve_static(self.web_dir, req_path)
        if resp.status == 200 { self.static_cache[rel] = resp.body }
        return resp
    }
}

impl http.Handler for Site {
    fn handle(self, req: Request) -> Response {
        if req.method != "GET" and req.method != "HEAD" {
            return Response.empty(405).with_header("Allow", "GET, HEAD")
        }
        if req.path == "/healthz" { return Response.text(200, "ok") }
        if req.path == "/api/version" { return self.version_json() }
        if req.path == "/api/examples" { return self.examples_list_json() }
        if req.path.startswith("/api/examples/") {
            return self.example_detail_json(req.path[14:])
        }
        return self.cached_static(req.path)
    }
}

fn env_or(name: str, fallback: str) -> str {
    let v = env.get(name)
    if v is not None { return v }
    return fallback
}

fn main() -> Result<None, io.IoError> {
    let port = env_or("PORT", "8080")
    let site = Site(
        web_dir=env_or("WEB_DIR", "web"),
        examples_dir=env_or("EXAMPLES_DIR", "web/examples"),
        version=env_or("TYPHOON_VERSION", "dev"),
        static_cache={},
    )
    return http.serve(f"0.0.0.0:{port}", site)
}
```

Handlers import `Request`/`Response` from `std.http.proto` and `Handler`/`serve` from `std.http` (no `pub import` in `RFC-0005`). `http.serve` infers `H = Site` and monomorphizes the loop directly around `Site.handle`.

### 3.3 Portable `std.http.proto` and WebAssembly rejection of `std.http`

`std.http.proto` compiles and runs identically on native, `wasmtime`, and the playground:

```typhoon
import std.http.proto

fn main() {
    let raw = "GET /pkg/app.wasm?v=1 HTTP/1.1\r\nHost: example.com\r\n\r\n".encode()
    let parsed = proto.parse_request(raw)
    if parsed is Ok {
        let maybe = parsed
        if maybe is not None {
            let req = maybe.request
            let rel = proto.resolve_static_path(req.path)
            if rel is Ok {
                print(req.method, rel, proto.mime_type(rel), req.query, req.keep_alive)
            }
        }
    }
    let out = bytes()
    proto.format_response(out, proto.Response.text(200, "ok"), "HEAD", True)
    print(out.decode().expect("utf-8"))
}
```

Expected output (`HEAD` preserves `Content-Length: 2` while omitting the body):

```text
GET pkg/app.wasm application/wasm v=1 True
HTTP/1.1 200 OK
Content-Type: text/plain; charset=utf-8
Content-Length: 2
Connection: keep-alive

```

Compiling a program importing `std.http` with `--target wasm` (or in the playground) fails at compile time via `RFC-0012` §4.6 #4:

```text
$ typhoon build --target wasm server.ty
error: `std.http` is only available on the native target
 --> server.ty:3:8
  |
3 | import std.http
  |        ^^^^^^^^ native-only standard library module
  |
  = help: `std.http` cannot run on WebAssembly; build a native binary with `typhoon build server.ty`
```

## 4. Reference-level design

> Each rule is stated once. Settled choices (§6) are specified directly; §4.2 specifies recommended Option **F1** for §7 Question 1.

### 4.1 Source layout, manifest, and `RFC-0012` constraints

Three files are added under `crates/std-sources/std/` and registered in `STD_SOURCE_MODULES` (sorted by `path`, `RFC-0012` §4.1 #2):

| Module path | Source file (`crates/std-sources/`) | `display_name` | `Targets` | Standard imports |
|---|---|---|---|---|
| `std.http` | `std/http.ty` | `<std>/http.ty` | `NativeOnly` | `std.http.proto`, `std.net`, `std.io`, `std.fs`, `std.time`, `std.signal` |
| `std.http.proto` | `std/http/proto.ty` | `<std>/http/proto.ty` | `Both` | *(none)* |
| `std.json` | `std/json.ty` | `<std>/json.ty` | `Both` | *(none)* |

Adherence to `RFC-0012`:
1. **No `extern` blocks** (§4.3 #2): all OS/runtime primitives come from built-ins and virtual `std` modules.
2. **Strict `Targets::Both` boundary** (§4.6 #3): `std.json` and `std.http.proto` never import `NativeOnly` modules.
3. **One meaning per path & no re-exports** (§4.2 #4, §4.4 #1): `std.http` declares no top-level item named `proto` (`import std.http.proto` is an import binding, not a declared item); `Request`, `Response`, `ParseError`, and `ParsedRequest` live canonically in `std.http.proto`.
4. **Definition-checked generics & no conditional `impl`** (§4.5 #3, §4.10 #2): no generic `pub struct`; `serve*<H: Handler>` are bounded free functions calling `handler.handle(req)` positionally (`docs/DESIGN.md` §3.11 #3).
5. **Library errors & `_`-prefixed state** (§4.4 #3, §4.10 #2): `io.IoError` cannot be constructed in source `std`, so `std.json` uses `str`, `std.http.proto` defines `ParseError`, and `std.http` propagates `io.IoError` from `std.net`. Stateful `JsonWriter` prefixes internal fields with `_` (documented unstable); plain-data structs expose normal fields.

### 4.2 `std.json`: Streaming JSON Writer (`Targets::Both`)

#### 4.2.1 API surface

| Owner | Item / Method | Signature | Semantics |
|---|---|---|---|
| `std.json` | `quote` | `pub fn quote(s: str) -> str` | RFC 8259 quoted string literal for `s`. |
| `std.json` | `JsonWriter` | `pub struct JsonWriter` | Streaming compact writer; unstable internal fields `_buf: bytes`, `_frames: list<int>`, `_state: int`. |
| `JsonWriter` | `new` | `pub fn new() -> Self` | Empty writer expecting one root value. |
| `JsonWriter` | `begin_object`, `end_object` | `pub fn ...(self)` | Write `{` (with `,` if needed) + push object frame / write `}` + pop frame. |
| `JsonWriter` | `begin_array`, `end_array` | `pub fn ...(self)` | Write `[` (with `,` if needed) + push array frame / write `]` + pop frame. |
| `JsonWriter` | `key` | `pub fn key(self, name: str)` | Write `,` (if not first key), escaped `name`, and `:`; await value. |
| `JsonWriter` | `null`, `bool`, `int`, `str` | `(self)`, `(self, v: bool\|int\|str)` | Write `null`, `true`/`false`, `f"{v}"`, or RFC 8259 quoted `v`. |
| `JsonWriter` | `float` | `pub fn float(self, v: float) -> Result<None, str>` | On `NaN`/`±inf` return `Err("json: non-finite float")` with no mutation; else write `f"{v}"` -> `Ok(None)` (§7 Q1). |
| `JsonWriter` | `field_null`, `field_bool`, `field_int`, `field_str` | `(self, k: str[, v])` | Shorthand for `self.key(k)` followed by the matching value method. |
| `JsonWriter` | `field_float` | `pub fn field_float(self, k: str, v: float) -> Result<None, str>` | Validates object-key state first (panics on misuse), then validates finiteness **before** emitting `,`/key so `Err` leaves `_buf` and state untouched. |
| `JsonWriter` | `to_bytes` | `pub fn to_bytes(self) -> bytes` | Panics unless root value is complete; returns fresh copy `self._buf[:]` (no aliasing across `clear()`). |
| `JsonWriter` | `to_str` | `pub fn to_str(self) -> str` | Panics unless root value is complete; returns `self._buf.decode().expect("valid utf-8")`. |
| `JsonWriter` | `clear` | `pub fn clear(self)` | Calls `_buf.clear()` (keeps capacity), clears `_frames`, resets `_state` for reuse. |

#### 4.2.2 RFC 8259 escaping, numbers, state machine, and parity

1. **String escaping** (`quote`, `str`, `key`): Scans `raw = s.encode()` in one O(n) pass:
   - `0x22` (`"`) -> `\"`, `0x5C` (`\`) -> `\\`, `0x08` -> `\b`, `0x0C` -> `\f`, `0x0A` -> `\n`, `0x0D` -> `\r`, `0x09` -> `\t`, remaining `0x00..=0x1F` -> lowercase `\u00xx`.
   - All other ASCII bytes (`0x20..=0x7F`, including `/`, `<`, `>`, `&`) and multi-byte UTF-8 (`0x80..=0xFF`, valid by `RFC-0006` §4.6) pass verbatim.
   - Fast path: if no byte needs escaping (`b < 0x20 or b == 0x22 or b == 0x5C`), emit `"`, `_buf.extend(s)`, `"` with zero slice copies; otherwise flush maximal clean spans `raw[run:i]` via `extend` plus escapes.
2. **Numbers**:
   - `int`: `f"{v}"` (signed base-10, exact for all 64-bit `int`, matching `print`; JS callers needing > 53-bit precision encode as strings).
   - `float`: tests finiteness portably via `((v.to_bits() >> 52) & 0x7FF) == 0x7FF` (`RFC-0009` §4.7; arithmetic right shift + `0x7FF` mask catches `NaN`, `+inf`, `-inf` while passing all finite binary64 values including `-0.0`). Finite floats use `f"{v}"` (`format_float` in `crates/runtime/src/lib.rs`, identical on both backends per `docs/DESIGN.md` §4.3): always valid RFC 8259 §6 with `.` or `e` (`0.0`, `-0.0`, `1.0`, `1.5`, `1e+20`, `1e-05`).
3. **State machine panics** (exit 101; duplicate object keys are allowed, O(depth) memory, matching Go `encoding/json` and Rust `serde_json` streaming writers):
   - Value method when expecting object key -> `json: expected object key`
   - Value method after root complete (`DONE`) -> `json: root value already written`
   - `key()` / `field_*()` when not expecting object key -> `json: key() requires an object awaiting a key`
   - `end_object()` outside object or right after `key()` -> `json: unexpected end_object()`
   - `end_array()` outside array -> `json: unexpected end_array()`
   - `to_str()` / `to_bytes()` before `DONE` -> `json: incomplete JSON document`
4. **Parity**: Compact UTF-8 (no extra whitespace or trailing newline), **byte-for-byte identical** across native, Node.js `--target wasm`, `wasmtime`, and the playground.

### 4.3 `std.http.proto`: Portable HTTP/1.1 Protocol, Paths, and MIME (`Targets::Both`)

#### 4.3.1 API surface

| Owner | Item / Method | Signature / Fields |
|---|---|---|
| `std.http.proto` | Constants | `pub const MAX_HEADER_BYTES: int = 8192`; `pub const DEFAULT_MAX_BODY_BYTES: int = 65536`. |
| `std.http.proto` | `Request` | `pub struct Request` — `method: str`, `target: str`, `path: str`, `query: str`, `version: str`, `headers: dict<str, str>`, `body: bytes`, `keep_alive: bool`. |
| `Request` | `header` | `pub fn header(self, name: str) -> str \| None` (`self.headers.get(name.lower())`). |
| `std.http.proto` | `Response` | `pub struct Response` — `status: int`, `headers: list<tuple<str, str>>`, `body: bytes`. |
| `Response` | Constructors & builder | `pub fn empty(status: int) -> Self`; `text(status, body: str)` (`text/plain; charset=utf-8`); `json(status, body: str)` (`application/json; charset=utf-8`); `bytes(status, content_type: str, body: bytes)` (no copy); `with_header(self, name: str, value: str) -> Self` (appends & returns `self`). |
| `std.http.proto` | `ParseError` | `pub struct ParseError` (`@derive(Eq, Repr)`) — `status: int` (`400`/`413`/`431`/`501`/`505`), `message: str`. |
| `std.http.proto` | `ParsedRequest` | `pub struct ParsedRequest` — `request: Request`, `consumed: int`. |
| `std.http.proto` | `parse_request` | `pub fn parse_request(buf: bytes, max_header_bytes: int = MAX_HEADER_BYTES, max_body_bytes: int = DEFAULT_MAX_BODY_BYTES) -> Result<ParsedRequest \| None, ParseError>` (`Ok(None)` = incomplete). |
| `std.http.proto` | `format_response` | `pub fn format_response(out: bytes, resp: Response, method: str, keep_alive: bool)` (appends wire response into `out`). |
| `std.http.proto` | `resolve_static_path` | `pub fn resolve_static_path(req_path: str) -> Result<str, ParseError>` (safe relative path or `Err(400)`). |
| `std.http.proto` | `mime_type`, `reason_phrase` | `pub fn mime_type(path: str) -> str`; `pub fn reason_phrase(status: int) -> str`. |

#### 4.3.2 Request parsing rules (`parse_request`)

1. **8 KiB header cap (`431`)**: Find `idx = buf.find("\r\n\r\n")`. If `idx == -1`: return `Err(431)` when `len(buf) >= max_header_bytes`, else `Ok(None)`. If `idx + 4 > max_header_bytes`, return `Err(431)`. Let `head_end = idx + 4`.
2. **Strict CRLF & UTF-8 (`400`)**: Reject NUL (`0x00`), bare `\r`, or bare `\n` in `head = buf[:idx]` with `400` (RFC 9112 §2.2); require valid UTF-8 (`head.decode()`); split on `"\r\n"`.
3. **Request line**: Split `lines[0]` on single ASCII space `" "` -> must yield **exactly 3** parts (`400` otherwise):
   - `method`: non-empty RFC 9110 `tchar` token (`0-9 A-Z a-z !#$%&'*+-.^_`|~`); handlers enforce allowed methods with `405` + `Allow`.
   - `target`: non-empty printable ASCII `0x21..=0x7E` starting with `"/"` (origin-form); split at first `"?"` into percent-encoded `path` and `query` (`""` if absent).
   - `version`: `"HTTP/1.1"` or `"HTTP/1.0"`; any other `HTTP/<d>.<d>` -> `505`; anything else -> `400`.
4. **Headers**: Each header line requires `":"`; `name` (before first `:`) must be a non-empty `tchar` token with no whitespace before `:` (RFC 9112 §5.1, rejects obs-fold -> `400`), stored ASCII-lowercased; `value` strips leading/trailing SP/HTAB and rejects CTL bytes (`< 0x20` except `0x09`, or `0x7F`) -> `400`. Duplicate `host` or duplicate `content-length` -> `400`; other duplicates join with `", "`.
5. **Mandatory `Host`**: `HTTP/1.1` requires non-empty `host` (`400` if absent/empty).
6. **Body framing**:
   - `transfer-encoding` present: `400` if `content-length` also present (RFC 9112 §6.3), else `501` (chunked request bodies out of scope in v1).
   - `content-length` present: must be non-empty ASCII digits `0`–`9` only (checked before `int.parse`, no sign/whitespace) and fit `int`, else `400`. If `> max_body_bytes`, return `413` immediately before buffering body bytes.
   - Let `total = head_end + content_length`. If `len(buf) < total`, return `Ok(None)`; else `body = buf[head_end:total]` (or `bytes()` when 0), `consumed = total`.
7. **Keep-alive**: Split lowercased `connection` header on `","` (OWS-trimmed): `HTTP/1.1` defaults `True` unless `"close"` appears; `HTTP/1.0` defaults `False` unless `"keep-alive"` appears and `"close"` does not.

#### 4.3.3 Response serialization (`format_response`)

1. Appends `HTTP/1.1 <status> <reason_phrase(status)>\r\n` directly into `out`.
2. **Header injection guard**: Every `(name, value)` in `resp.headers` must have a non-empty `tchar` `name` and no `\r`, `\n`, or NUL (`0x00`); violation panics (`http: invalid response header`).
3. **Auto-filled framing headers**: Ignores any caller-supplied `Content-Length` or `Connection` (case-insensitive).
   - `100 <= status <= 199`, `204`, or `304`: omits `Content-Length` and `resp.body`.
   - `method == "HEAD"` (all other statuses): emits `Content-Length: <len(resp.body)>\r\n` and **omits `resp.body`** (RFC 9110 §9.3.2).
   - All other responses: emits `Content-Length: <len(resp.body)>\r\n` and writes `resp.body` after `\r\n`.
   - Always emits `Connection: keep-alive\r\n` or `Connection: close\r\n`.
4. **`reason_phrase`**: Standard phrases for `200`, `201`, `204`, `301`, `302`, `304`, `400`, `403`, `404`, `405`, `413`, `431`, `500`, `501`, `503`, `505`; `""` otherwise. `Date` / `Server` omitted in v1 (reverse proxy supplies them; avoids calendar formatting per `RFC-0010` §4.7 #7).

#### 4.3.4 Static path validation (`resolve_static_path`) and MIME table (`mime_type`)

1. **`resolve_static_path(req_path)`**:
   - Requires leading `"/"` (else `400`).
   - **Percent-decode**: `%XX` requires two ASCII hex digits (`0-9 a-f A-F`), else `400`; `+` stays literal; `%00` -> `400`; result must pass `decoded.decode()` (valid UTF-8), else `400`.
   - **Root & trailing slash**: `"/"` -> `Ok("index.html")`. Strip leading `"/"`; if remainder ends with `"/"`, append `"index.html"` (`"/docs/"` -> `"docs/index.html"`, while `"//"` -> `"/index.html"` fails empty-segment check below).
   - **Segment whitelist**: Split on `"/"`. Every segment must be non-empty, `!= "."`, `!= ".."`, and every byte `b` in `seg.encode()` must satisfy `b >= 0x20`, `b != 0x7F`, `b != 0x5C` (`\`), `b != 0x2F` (`/`). Rejects `/../etc/passwd`, `/%2e%2e/etc/passwd`, `/./x`, `/a//b`, `/a\b`, `/%5c..` with `400`. Returns `Ok("/".join(segments))`.
2. **`mime_type(path)`** (case-insensitive extension after last `"."` in final segment):
   `.html`/`.htm` -> `text/html; charset=utf-8`; `.js`/`.mjs` -> `text/javascript; charset=utf-8`; `.css` -> `text/css; charset=utf-8`; `.wasm` -> `application/wasm`; `.json` -> `application/json; charset=utf-8`; `.svg` -> `image/svg+xml`; `.png` -> `image/png`; `.jpg`/`.jpeg` -> `image/jpeg`; `.gif` -> `image/gif`; `.webp` -> `image/webp`; `.ico` -> `image/x-icon`; `.txt`/`.ty` -> `text/plain; charset=utf-8`; `.woff2` -> `font/woff2`; default -> `application/octet-stream`.

### 4.4 `std.http`: Native-Only HTTP/1.1 Server (`Targets::NativeOnly`)

#### 4.4.1 API surface

| Item | Signature | Semantics |
|---|---|---|
| `Handler` | `pub trait Handler { fn handle(self, req: proto.Request) -> proto.Response }` | Monomorphized handler trait. |
| `ServerConfig` | `pub struct ServerConfig` + `pub fn default() -> Self` | Defaults: `max_header_bytes=8192`, `max_body_bytes=65536`, `idle_timeout_ms=30000`, `drain_timeout_ms=1500`, `error_drain_ms=200`, `accept_backoff_ms=100`, `max_connections=1024`, `access_log=True`. |
| `serve`, `serve_with` | `pub fn serve<H: Handler>(addr: str, handler: H) -> Result<None, io.IoError>` (+ `config: ServerConfig`) | Calls `net.listen(addr)?` and delegates to `serve_listener`. |
| `serve_listener` | `pub fn serve_listener<H: Handler>(ln: net.TcpListener, handler: H, config: ServerConfig) -> Result<None, io.IoError>` | Runs event loop on an already-bound listener (enabling `"127.0.0.1:0"` + `local_addr()` tests and future `listen_with`), closing `ln` before returning `Ok(None)`. |
| `serve_static` | `pub fn serve_static(root_dir: str, req_path: str) -> proto.Response` | `proto.resolve_static_path` -> `fs.is_file` -> `fs.read_bytes` -> `200` (`mime_type`), `400`, or `404`. |

Non-positive `ServerConfig` limits (`max_header_bytes <= 0`, `max_body_bytes < 0`, `idle_timeout_ms <= 0`, `drain_timeout_ms < 0`, `error_drain_ms < 0`, `accept_backoff_ms <= 0`, `max_connections <= 0`) panic before binding (`http: invalid ServerConfig`).

#### 4.4.2 Event loop and connection state machine (`RFC-0013` integration)

`serve_listener` calls `signal.catch_shutdown()`, creates `p = net.poller()?`, calls `p.register_listener(ln, 0)?`, and tracks active sockets in `conns: dict<int, Conn>` (tokens `1, 2, ...`). Private `Conn` fields: `stream: net.TcpStream`, `state: int` (`STATE_READING = 0`, `STATE_WRITING = 1`, `STATE_DRAINING = 2`), `read_buf: bytes`, `write_buf: bytes`, `write_off: int`, `keep_alive: bool`, `close_with_drain: bool`, `last_active_ns: int`, `req_start_ns: int`, `drain_deadline_ns: int`, and access-log fields (`log_method`, `log_path`, `log_status`, `log_bytes`).

1. **`Poller.wait(wait_ms)` & timeout**: `-1` when `len(conns) == 0`, `not accept_paused`, and `not closing` (0% idle CPU; wakes immediately on connection or `SIGTERM`/`SIGINT` via `RFC-0013` §4.6 #4's self-pipe). Otherwise `max(0, (earliest - now + 999_999) // 1_000_000)` over all `conns` deadlines (`last_active_ns + idle_timeout_ns` or `drain_deadline_ns`), `accept_resume_ns`, and `shutdown_deadline_ns`. `p.wait` is level-triggered and drains the signal pipe before returning `Ok([])`.
2. **`accept` & `EMFILE` backoff**: On token `0` readable (`not closing`, `not accept_paused`), loop `ln.accept()`:
   - `Err` + `would_block()`: `break` (transient `EINTR`/`ECONNABORTED`/Linux protocol errors are absorbed inside `RFC-0013` §4.5 #3).
   - `Err` + `not would_block()` (`EMFILE`/`ENFILE`/`ENOBUFS`/`ENOMEM` since `ln` is open): `eprint("http accept paused:", e.message())`, `p.unregister(0)`, `accept_paused = True`, `accept_resume_ns = now + accept_backoff_ns`, `break`. Re-registers `p.register_listener(ln, 0)` once `now >= accept_resume_ns` (and `not closing`, `len(conns) < max_connections`).
   - `Ok(s)`: `p.register(s, seq, True, False)` (close `s` on `Err`), insert `Conn` in `STATE_READING`, `seq += 1`. If `len(conns) >= max_connections`, `p.unregister(0)` until a connection closes.
3. **Reading (`STATE_READING`)**: Record `req_start_ns = now` when `len(read_buf) == 0`. Call `stream.read_into(read_buf, 4096)` (strictly positive `4096`, avoiding `RFC-0013` §4.4 #1's `max <= 0` panic). Ignore `would_block()`; close on other `Err` or `Ok(0)` (EOF). On `Ok(n > 0)`, update `last_active_ns = now` and call `proto.parse_request(read_buf, max_header_bytes, max_body_bytes)`:
   - `Ok(None)`: keep reading (`read_buf` bounded to `<= max_header_bytes + 4096` for headers and `<= head_end + max_body_bytes + 4096` for bodies).
   - `Err(err)` (`400`/`413`/`431`/`501`/`505`): format `proto.Response.text(err.status, err.message)` with `keep_alive = False`, `close_with_drain = True`, log `"-"` / `"-"`, and enter step 4.
   - `Ok(parsed)`: clear `read_buf` in O(1) if `consumed == len(read_buf)` else `read_buf = read_buf[consumed:]`; `keep = req.keep_alive and not closing`; `resp = handler.handle(req)`; record log fields (`bytes = 0` for `HEAD`/`204`/`304`/`1xx`, else `len(resp.body)`); `write_buf.clear()`; `proto.format_response(write_buf, resp, req.method, keep)`; `write_off = 0`; enter step 4.
4. **Optimistic first write & partial-write draining (`STATE_WRITING`)**: Attempt `stream.write_from(write_buf, write_off)` immediately before calling `p.modify` (completes small responses like `/healthz` or 50 KB static files in one syscall with zero `p.modify` calls). Advance `write_off += w` (`last_active_ns = now` when `w > 0`); close on non-`would_block` `Err`. If `write_off < len(write_buf)`, set `STATE_WRITING` and `p.modify(tok, False, True)`, resuming on `ev.is_writable()`. When `write_off >= len(write_buf)`:
   - Emit access log (§4.4.4).
   - If `close_with_drain`: enter step 5.
   - Else if `not keep_alive` or `closing`: `conns.pop(tok).stream.close()`.
   - Else: `write_buf.clear()`, `write_off = 0`; if `state != STATE_READING`, switch to `STATE_READING` and `p.modify(tok, True, False)`. If pipelined bytes remain in `read_buf`, reset `req_start_ns = time.monotonic_ns()` and loop back to `parse_request` (max 16 pipelined requests per tick to prevent peer starvation).
5. **Reliable error delivery (`STATE_DRAINING`, `RFC-0013` §4.4 #4, §4.10)**: Closing with unread request bytes triggers TCP `RST`, which can drop `400`/`431` responses. After writing the error response: (1) `p.modify(tok, True, False)` **first** (prevents Linux post-`SHUT_WR` `POLLOUT` spin); (2) `stream.shutdown_write()` (FIN; close immediately on `Err`); (3) set `STATE_DRAINING` with `drain_deadline_ns = now + error_drain_ns` (200 ms); (4) on `ev.is_readable()`, drain into a reused 4 KiB scratch buffer via `read_into(drain_buf, 4096)` until `Ok(0)`, non-`would_block` `Err`, or `drain_deadline_ns`, then `close()`.
6. **Slow-client isolation & 30 s idle timeout**: Silent/slow sockets never block other connections. Each tick scans `conns.keys()` (snapshot) and closes any `READING`/`WRITING` socket with `now - last_active_ns >= idle_timeout_ns` (30 s) or `DRAINING` socket past `drain_deadline_ns`. `stream.close()` auto-detaches from `p` (`RFC-0013` §4.2 #3) and resumes `ln` if `max_connections` had paused it.
7. **Graceful shutdown (`SIGTERM`/`SIGINT`)**: When `not closing and signal.shutdown_requested()`: set `closing = True`, `shutdown_deadline_ns = now + drain_timeout_ns` (1500 ms, leaving 500 ms margin inside a 2 s `docker stop`); immediately `ln.close()` (`accept_paused = False`); close all idle connections (`STATE_READING` and `len(read_buf) == 0`); keep in-flight connections (`STATE_WRITING`/`STATE_DRAINING`, and `STATE_READING` with buffered partial bytes `len(read_buf) > 0` to finish their one request with `Connection: close`). Exit when `len(conns) == 0` or `now >= shutdown_deadline_ns`, close remaining sockets, `ln.close()`, `p.close()`, and return `Ok(None)` -> exit code **0**. (Second signal exits 143/130 per `RFC-0010` §4.5 #3.)

#### 4.4.3 Static files (`serve_static`), symlinks, and caching

- `serve_static(root_dir, req_path)` validates `req_path` with `proto.resolve_static_path`, trims trailing `"/"` on `root_dir`, checks `fs.is_file(f"{root}/{rel}")` (`404` if `False`), reads via `fs.read_bytes` (`404` on `Err` to avoid path leaks / TOCTOU `500`), and returns `Response.bytes(200, proto.mime_type(rel), data)`.
- **Symlink assumption**: Because `std.fs` (`RFC-0010` §4.9 #5) lacks `realpath`/`lstat`, `serve_static` assumes `root_dir` has no symlinks escaping `root_dir` (satisfied by `web/build.sh` and container builds); symlink hardening follows once `std.fs` adds `realpath`/`O_NOFOLLOW`.
- **Caching**: `serve_static` is stateless (Typhoon forbids mutable module globals, `docs/DESIGN.md` §3.3, and local development sees disk edits immediately). Production servers with immutable bundles cache `dict<str, bytes>` inside their `Handler` struct keyed by `resolve_static_path`'s relative path (§3.2), bounding memory to bundle size (a few MB, well below 64 MB RSS).

#### 4.4.4 Access logging

When `config.access_log` is `True`, `std.http` writes one unbuffered line per completed response to stderr via `RFC-0010` `eprint`:

```text
<method> <path> <status> <bytes> <duration_ms>ms
```

Examples: `GET /healthz 200 2 0.1ms`, `GET /pkg/typhoon_playground_bg.wasm 200 184320 1.4ms`, `POST /healthz 405 0 0.0ms`, `- - 431 25 0.2ms`. Unparsed protocol errors log `- -`; parsed paths are already guaranteed printable ASCII `0x21..=0x7E` (no log-line injection). `<duration_ms>` formats `float(time.monotonic_ns() - req_start_ns) / 1_000_000.0` with `:.1f`. Because `eprint` issues one unbuffered `write(2)` (`RFC-0010` §4.2 #1–#2), lines appear in `docker logs` within well under 1 s.

### 4.5 Alignment with `H2` / `H3` web backend and container criteria

| `docs/DESIGN.md` §8 (`H2` / `H3`) criterion | Supporting APIs & rules | Verification |
|---|---|---|
| Static files (`web/` incl. `.wasm`), `/healthz`, `/api/examples`, `/api/examples/<name>`, `/api/version` | `http.Handler`, `proto.Request`/`Response`, `json.JsonWriter`, `resolve_static_path`, `mime_type` (`.wasm` -> `application/wasm`), `serve_static`, `fs.list_dir`/`read_text`/`read_bytes` | Golden + `driver/tests/std_http.rs` + `H3` headless browser & sha256 check |
| One stderr access log line per request, visible ≤ 1 s in `docker logs` | Unbuffered `eprint` on response completion (§4.4.4) | `driver/tests/std_http.rs` stderr timing + `H3` container check |
| Single-thread `poll` loop as library; multi-process/replica scaling; TLS at reverse proxy | `std.http` over `RFC-0013` `std.net`; zero language concurrency changes | Source `std` module under `crates/std-sources` |
| Robustness: 404, 405 (+ `Allow`), 400, 431 (> 8 KiB), 413, traversal blocked, slow clients isolated, 30 s idle close | `parse_request`, `MAX_HEADER_BYTES=8192`, `resolve_static_path`, `STATE_DRAINING` (`shutdown_write()`), non-blocking `Poller`, `idle_timeout_ms=30000` | Golden (`std.http.proto`) + `driver/tests/std_http.rs` |
| Load & soak (1-CPU container: 50 conc. × 30 s `/healthz` ≥ 3,000 rps p99 ≤ 20 ms, 50 KB ≥ 1,000 rps p99 ≤ 50 ms, 0 err; 1 h × 50 rps RSS ≤ 64 MB; 500 idle p99 recorded) | Monomorphized `serve<H>`, optimistic first `write_from`, reusable `bytes` buffers (`ty_alloc_atomic`), app-level `dict<str, bytes>` cache, `RFC-0013` `TCP_NODELAY`/`backlog=128`/inline `would_block()` | **Empirical in `H3`**, not claimed here: `--cpus=1` container benchmark (`wrk`/`oha`) + cgroup RSS sampling |
| Distroless ≤ 40 MB; ready ≤ 1 s; `docker stop` ≤ 2 s exit 0 with in-flight drain | Embedded source `std`, direct `listen()` + `serve()`, `signal.catch_shutdown()` + `RFC-0013` self-pipe + `drain_timeout_ms=1500` | `driver/tests/std_http.rs` `SIGTERM` + `H3` Docker CI |

### 4.6 Zero-diff invariant, binary size, and compile-time costs

1. **Zero diff for non-users**: Per `RFC-0012` §4.8 #3, programs not importing `std.json`, `std.http.proto`, or `std.http` load none of them and emit **byte-identical** LLVM IR and user `.wasm`.
2. **Zero runtime / host ABI impact**: Zero new `libtyphoon_runtime.a` exports, `typhoon_rt.wasm` +0 B with unchanged export table and function bodies, zero new host imports, and zero `loader.js`/`web/` changes.
3. **Expected scale & costs** (measured at implementation, §7): `std/json.ty` ~250–350 lines (~10 KiB), `std/http/proto.ty` ~350–500 lines (~16 KiB), `std/http.ty` ~400–600 lines (~20 KiB) — ~1,000–1,450 lines total (~40–55 KiB raw, ~12–16 KiB gzipped in `typhoon` and `typhoon_playground_bg.wasm`). On-demand front-end parsing adds an estimated few milliseconds when imported (0 ms otherwise). Without `codegen-wasm` function-level DCE (`RFC-0012` §4.8 #4), importing `std.json` emits only `std.json` into user `.wasm` and not `std.http.proto`, and vice versa.

### 4.7 Testing and verification

1. **Milestone enforcement**: Every new golden case MUST carry the milestone enforced by `CURRENT_MILESTONE` at landing time (or raise `CURRENT_MILESTONE` in the same PR), and CI MUST report **`0 ignored`** in the golden summary (`RFC-0012` §4.9 #3, `RFC-0013` §4.11 #1).
2. **`RFC-0012` workspace invariants**: Automatically verify file/manifest bijection, zero warnings/errors, disjointness with virtual `std`, one-meaning-per-path, no `extern`/`fn main`, definition-checked generics, and valid wasm emission for `std.json` and `std.http.proto`.
3. **Dual-backend golden (`tests/run/`, native + `wasmtime` byte-identical)**:
   - **`std.json`**: §3.1 example; all RFC 8259 escapes (`"`, `\`, `\b`/`\x08`, `\f`/`\x0c`, `\n`, `\r`, `\t`, `\x00`..`\x1f` lowercase `\u00xx`); ASCII and multi-byte UTF-8 passthrough (`café`, CJK, emoji, unescaped `/`); 64-bit `int` extremes (`0`, `-1`, `9223372036854775807`, `-9223372036854775807 - 1`); finite floats (`0.0`, `-0.0`, `1.0`, `1e+20`, `1e-05`); `NaN`/`±inf` returning `Err` without mutating writer state; `clear()` reuse and `to_bytes()` non-aliasing; all six misuse panics (§4.2.2 #3, `# exit: 101`, `# stderr-exact:`).
   - **`std.http.proto`**: `GET`/`HEAD`/`POST` with `Content-Length`, HTTP/1.1 & HTTP/1.0 keep-alive/close, pipelined `consumed`, query split, `req.header()`, repeated headers; incomplete `Ok(None)`; 8192-byte accepted vs. 8193-byte `431`; missing/duplicate `Host` (`400`), duplicate/invalid `Content-Length` (`400`), oversized `Content-Length` (`413`), `Transfer-Encoding` (`501`) and `Transfer-Encoding`+`Content-Length` (`400`), bare `\n`/obs-fold/space-before-`:` (`400`), `HTTP/2.0` (`505`), malformed request line (`400`); `format_response` (`Content-Length`, `Connection`, `HEAD` empty body, `204`, `405`+`Allow`, CR/LF panic); `resolve_static_path` (`/`, `/sub/`, percent-decoded UTF-8, rejecting `..`/`%2e%2e`/`.`/`//`/`\`/`%5c`/`%00`/`%ZZ`/bad UTF-8); `mime_type` (`.wasm`, `.html`, `.js`, `.css`, `.json`, `.svg`, `.png`, `.ty`, `.WASM`, none).
4. **Native-only & negative golden**: `tests/run/` (`# wasm: error only available on the native target`) for direct/indirect `std.http` imports; `tests/fail/` for non-`Handler` passed to `http.serve`, unknown items, invalid method calls.
5. **Driver integration (`crates/driver/tests/std_http.rs`)**: Uses `net.listen("127.0.0.1:0")` + `local_addr()` + `http.serve_listener` (hard ≤ 5 s timeout killing children): 50 concurrent requests + keep-alive + `HEAD`; `404`/`405`(+`Allow`)/`400`/`431` (delivered intact without TCP `RST` while client writes)/`413`/`501`/traversal; slow-client isolation; idle timeout (`idle_timeout_ms=300`); multi-MB partial write to slow reader; static files (`.`/`index.html`/`.wasm` MIME/sha256); stderr access logs within 1 s; `SIGTERM` draining an in-flight response with `Connection: close` and exiting 0 in ≤ 2 s.
6. **CI gate**: `fmt`, `clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`0 ignored`, Linux + macOS), `cargo build -p typhoon-playground --target wasm32-unknown-unknown`, zero diff on IR/WAT snapshots and `typhoon_rt.wasm`, `web/build.sh`, `bench/compile_time.py --check`.

### 4.8 Self-hosting reuse and forward-compatible evolution

1. **Self-hosting (`B2`–`B5`)**: `std.json` directly serves structured compiler diagnostics, AST/HIR/metrics dumps, and `examples/index.json` generation; `std.http.proto` demonstrates pure-Typhoon byte/string scanning patterns reusable in `B2`–`B3`.
2. **Additive evolution (zero breaking changes)**:
   - **`enum` + `match` (`RFC-0008`, `B1`)**: `std.json` can add `pub enum JsonValue`, `json.parse`, and `json.encode` alongside `JsonWriter`; `std.http.proto` can add typed enums via new functions without changing `Request`, `Response`, `ParseError`, or `parse_request`.
   - **Compile-time reflection (`B1` / a later RFC)**: A future `pub trait ToJson { fn to_json(self, w: json.JsonWriter) -> Result<None, str> }` with `@derive(ToJson)` writes straight into `JsonWriter` with no intermediate value tree and full compatibility with hand-written callers (Option **F1** aligns `float()` with fallible `ToJson`).
   - **Opt-in private fields (`RFC-0005` §4.9, `RFC-0012` §4.4 #3)** & **`pub import` (a later RFC)**: Making `JsonWriter._*` private and optionally re-exporting `Request`/`Response`/`ParseError` from `std.http` are both purely additive.

### 4.9 Documentation updates upon acceptance

Update `docs/DESIGN.md` §4.6 (list `std.json`, `std.http.proto`, `std.http` on implementation) and §8 (`H2` row: link `RFC-0014`). No accepted RFC decisions are superseded.

### 4.10 Future possibilities

All additive: JSON parsing & `JsonValue` (`RFC-0008`); `@derive(ToJson)` via compile-time reflection; HTTP client (`std.http.client`); chunked request/response bodies & streaming file responses; `realpath`/`O_NOFOLLOW` symlink hardening; `Date`/`ETag`/`Range` headers; aggregate `header_timeout_ms`; private struct fields & `pub import`; `codegen-wasm` function-level DCE; per-thread HTTP workers in `M6`.

## 5. Drawbacks

1. **Two imports for HTTP servers**: Without `pub import` (`RFC-0005`), servers import `Request`/`Response` from `std.http.proto` and `Handler`/`serve` from `std.http` (§6.4).
2. **Write-only JSON boilerplate**: Imperative `JsonWriter` calls until compile-time reflection (`@derive(ToJson)`) lands; no JSON parser in v1.
3. **Whole-file static reads & symlink assumption**: `serve_static` loads whole files via `fs.read_bytes` (fine for multi-MB web assets, not multi-GB downloads) and assumes no escaping symlinks under `root_dir` until `std.fs` adds `realpath`/`lstat`.
4. **Convention-only encapsulation on `JsonWriter`**: `_`-prefixed fields are not compiler-enforced private yet (`RFC-0012` §4.4 #3).
5. **Single-threaded handler execution**: A slow synchronous `Handler.handle` blocks other connections on that worker; scale via multiple processes/replicas and app-level caching.
6. **HTTP/1.1 only, no TLS or chunked request bodies**: Terminated at a reverse proxy.
7. **Wasm binary size without DCE**: Importing `std.json` or `std.http.proto` emits all its non-generic functions into user `.wasm` until `codegen-wasm` adds DCE (`RFC-0012` §4.8 #4).

## 6. Alternatives

Choices in §6.1 and §6.3–§6.6 are settled (*Chosen*). §6.2 is open for maintainer decision (§7 Question 1).

### 6.1 `std.json` API shape *(Chosen)*

- **J1 *(Chosen)*: Write-only streaming `JsonWriter` + `json.quote`** (§4.2). Zero value-tree allocation, needs no `enum`, composes with future `@derive(ToJson)`.
- **J2: `int`-tagged `JsonValue` struct + `encode`**. Pre-`enum` makeshift that becomes breaking debt once `RFC-0008` lands and allocates trees per response.
- **J3: Add JSON parsing now**. Outside `H2`/`H3` scope and premature before `RFC-0008` `enum` + `match`.

### 6.2 `JsonWriter` behavior on `NaN` and `±inf` *(Open — Question 1, §7)*

RFC 8259 §6 forbids `NaN` and `Infinity` tokens. Mainstream comparisons:

| Language / Library | Behavior on `NaN` / `±inf` | Notes |
|---|---|---|
| **Go `encoding/json`** | Returns `error` (`json: unsupported value: NaN`/`+Inf`) | Strictly RFC 8259; fails cleanly without crashing the server. |
| **Rust `serde_json`** | `to_string` serializes non-finite `f64` as `null`; `Number::from_f64` returns `None` | Valid RFC 8259, though `to_string` silently turns numeric errors into `null` unless validated via `Number::from_f64`. |
| **Python `json.dumps`** | Emits non-standard `NaN`/`Infinity` by default; `allow_nan=False` raises `ValueError` | Non-RFC-8259 default breaks strict parsers (JS `JSON.parse`, Go, Rust). |
| **JavaScript `JSON.stringify`** | Silently emits `null` | Valid RFC 8259, but hides numeric anomalies. |

Options for `JsonWriter.float()` and `field_float()`:
- **F1 *(Recommended)*: Return `Result<None, str>` (`Err("json: non-finite float")`, no writer mutation)**. Matches Go `encoding/json` and Python `allow_nan=False`, prevents panicking a single-process server (exit 101), and aligns with fallible `ToJson`. Trade-off: `?`/handling on float writes (`int`/`str`/`bool`/`null` stay infallible).
- **F2: `panic` (exit 101)**. Infallible call sites, but one unchecked float crashes the server process.
- **F3: Emit `null`**. Matches JS `JSON.stringify` / `serde_json::to_string`; never fails or panics, but silently loses numeric anomalies.

*(Emitting non-standard `NaN`/`Infinity` is rejected because RFC 8259 and browser `JSON.parse` forbid them.)*

### 6.3 `std.http` routing & handler abstraction *(Chosen)*

- **R1 *(Chosen)*: `pub trait Handler` + monomorphized `serve*<H: Handler>`** (§4.4). Needs no closures/trait objects, zero indirect-call overhead, state lives in a `struct`.
- **R2: Callback `Router`**. Needs function values/closures or trait objects (unavailable in `H2`).
- **R3: Pull `Server.next_request()`**. Leaks partial writes, keep-alive, and `shutdown_write()` draining onto callers.

### 6.4 Module split: `std.http.proto` vs. monolithic `std.http` *(Chosen)*

- **M1 *(Chosen)*: Portable `std.http.proto` (`Targets::Both`) + native-only `std.http` (`Targets::NativeOnly`)** (§4.1, §4.3). Complies with `RFC-0012` §4.6 #3 and enables dual-backend golden + playground testing. Trade-off: two imports until `pub import` exists (§5 #1).
- **M2: Monolithic native-only `std.http`**. Single import path, but protocol/traversal cases cannot run on `wasmtime` or in the playground.

### 6.5 Static file caching *(Chosen)*

- **S1 *(Chosen)*: Stateless `http.serve_static`; app-owned `dict<str, bytes>` cache in `Handler`** (§4.4.3). Honors no-mutable-globals, keeps dev reloads live, gives apps explicit cache control.
- **S2: Built-in cache struct in `std.http`**. Thin wrapper over `dict<str, bytes>`, easily added later if needed.

### 6.6 `parse_request` return shape *(Chosen)*

- **P1 *(Chosen)*: `Result<ParsedRequest \| None, ParseError>`** (§4.3.1). Idiomatic `RFC-0004` `?` + `is None` narrowing, zero `enum` dependency, must-use checked.
- **P2: Struct with `int` status tag**. Error-prone, bypasses `Result` must-use checking.

## 7. Unresolved questions

1. **`JsonWriter` behavior on `NaN` and `±inf` (§6.2)**:
   - **Option F1 *(Recommended)***: `float()` and `field_float()` return `Result<None, str>` (`Err("json: non-finite float")`) without mutating writer state.
   - **Option F2**: `float()` and `field_float()` panic (exit 101).
   - **Option F3**: `float()` and `field_float()` emit `null`.

**To verify during implementation.** The implementation PR (and `H3` benchmarks) will measure and report these items; any finding contradicting this RFC reopens the corresponding detail:

1. **Binary & playground sizes**: Raw and compressed delta of `typhoon`, `typhoon_playground_bg.wasm` (`web/build.sh`), and user `.wasm` importing `std.json` vs. `std.http.proto` (§4.6 #3).
2. **Compile time & zero diff**: `bench/compile_time.py --check`, byte-identical existing IR/WAT snapshots, and `typhoon_rt.wasm` +0 B with unchanged exports/bodies (§4.6 #1–#2).
3. **Linux & macOS network behavior**: Reliable `431` via `modify(tok, True, False)` + `shutdown_write()` + `STATE_DRAINING`, `EMFILE` backoff, slow-client isolation, and `SIGTERM` drain ≤ 2 s (§4.7 #5).
4. **Empirical `H3` container load & soak**: `--cpus=1` 50-conc. × 30 s `/healthz` and 50 KB static rps/p99, 500 idle keep-alive p99, 1 h × 50 rps cgroup RSS, distroless image ≤ 40 MB, startup ≤ 1 s, and `docker stop` ≤ 2 s (§4.5).

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | Pending |
| **Status** | Draft |
| **Outcome** | Pending maintainer review and decision on §7 Question 1 (recommended: **Option F1**). |
| **Decision rationale** | Pending. |
