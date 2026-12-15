# RFC-0014: Source-Written Standard Libraries: `std.json` and `std.http`

- **RFC Number**: 0014
- **Title**: Source-Written Standard Libraries: `std.json` and `std.http`
- **Status**: Accepted
- **Start Date**: 2026-12-13
- **Decision Date**: 2026-12-13
- **Depends on**: RFC-0001 (Accepted, [#55](https://github.com/Kilerd/typhoon/pull/55)), RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59)), RFC-0005 (Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60)), RFC-0006 (Accepted, [#69](https://github.com/Kilerd/typhoon/pull/69)), RFC-0009 (Accepted, [#74](https://github.com/Kilerd/typhoon/pull/74)), RFC-0010 (Accepted, [#75](https://github.com/Kilerd/typhoon/pull/75)), RFC-0011 (Accepted, [#78](https://github.com/Kilerd/typhoon/pull/78)), RFC-0012 (Accepted, [#82](https://github.com/Kilerd/typhoon/pull/82)), RFC-0013 (Accepted, [#84](https://github.com/Kilerd/typhoon/pull/84))
- **Related**: RFC-0007 (C Foreign Function Interface, Accepted, [#70](https://github.com/Kilerd/typhoon/pull/70)), RFC-0008 (Enums and Pattern Matching, Accepted, [#72](https://github.com/Kilerd/typhoon/pull/72))
- **Implementation Order**: After `H1` (`RFC-0009`–`0011`) and `H2` prerequisites `RFC-0012` (source `std` modules) and `RFC-0013` (`std.net`). `std.json` and `std.http.proto` depend only on `RFC-0009` and `RFC-0012`; `std.http` adds `RFC-0010`, `RFC-0011`, and `RFC-0013`. Independent of `RFC-0008` (`enum`/`match`, `B1`). Milestone `H2` (`docs/DESIGN.md` §8), feeding into `H3`.
- **Tracking**: [#85](https://github.com/Kilerd/typhoon/pull/85)

## 1. Summary

This RFC defines Typhoon's first three source-written standard library modules (`RFC-0012`) under `crates/std-sources/std/`:

1. **`std.json` (`Targets::Both`)**: Write-only streaming RFC 8259 JSON encoder (`JsonWriter` and `json.quote`), with no value tree and no parser (§4.2, §6.1).
2. **`std.http.proto` (`Targets::Both`)**: Portable HTTP/1.1 framing, IMF-fixdate `Date` formatting, static path validation, and MIME table (§4.3).
3. **`std.http` (`Targets::NativeOnly`)**: Single-threaded non-blocking HTTP/1.1 server built on `RFC-0013` `std.net` (`Handler` trait, monomorphized `serve*`, `ServerConfig`, `serve_static`), with request/idle timeouts, `EMFILE` backoff, reliable error/close draining, graceful `SIGTERM` shutdown, and stderr access logging (§4.4).
4. **Zero runtime/ABI changes**: Pure Typhoon source with zero `extern` blocks, zero new runtime or `typhoon_rt.wasm` exports, and byte-identical IR/wasm for non-users (§4.6).
5. **Error-returning non-finite floats (Option F1)**: `JsonWriter.float()` and `field_float()` return `Result<None, str>` on `NaN` and `±inf` without mutating writer state (§4.2, §6.2, §8).

Design options are compared in §6; the decision record is in §8.

## 2. Motivation

Milestones `H2`/`H3` (`docs/DESIGN.md` §8) require a web backend serving static playground assets (including `.wasm`), `/healthz`, and read-only JSON endpoints (`/api/examples`, `/api/examples/<name>`, `/api/version`) in a ≤ 40 MB distroless container behind a TLS-terminating reverse proxy.

`RFC-0009`–`0013` provide `bytes`, file/signal/time/stderr primitives, embedded source `std` modules, and non-blocking `std.net` sockets. Writing `std.json`, `std.http.proto`, and `std.http` in Typhoon source avoids duplicating struct/trait/generic logic in `sema` and `crates/runtime`, keeps `std.json` and `std.http.proto` dual-backend and playground-usable while isolating `std.net`/`std.signal` in `std.http` (`Targets::NativeOnly`), and requires neither `enum`/`match` (`B1`), closures, trait objects, nor language-level concurrency (`M6`).

| Goal | Design consequence |
|---|---|
| Python-like readability | `JsonWriter` (`field_str`/`field_int`), `Response.text`/`json`/`bytes`, `http.serve(addr, site)?`. |
| Rust-like strong typing | `Request`, `Response`, `ParseError`, `Result<ParsedRequest \| None, ParseError>`, `H: Handler`. |
| `struct`, not `class` | Handler state lives in a user `struct` implementing `http.Handler`. |
| Single binary & speed | Embedded `include_str!`; monomorphized `serve<H>`, zero-copy body writes, coarse 1 s timer sweep. |
| Two backends, one behavior | `std.json` & `std.http.proto` match byte-for-byte on native/wasm; `std.http` rejected on wasm. |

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

Control bytes (`0x00`–`0x1F`), `"`, and `\` follow RFC 8259; valid non-ASCII UTF-8 passes through unchanged; finite floats keep `print`'s shortest round-trip format; and `NaN`/`±inf` return `Err` without mutating the writer (§4.2, §6.2).

### 3.2 Complete website backend (`std.http` + `std.json`)

Serves static playground assets (including `.wasm`), `/healthz`, `/api/version`, `/api/examples`, and `/api/examples/<name>`, with `405` + `Allow`, `404`, stderr access logging, 10 s request and 30 s idle timeouts, and graceful `SIGTERM` shutdown:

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
    if v is not None {
        if len(v) > 0 { return v }
    }
    return fallback
}

fn main() -> Result<None, io.IoError> {
    let port = env_or("PORT", "8080")
    let web_dir = env_or("WEB_DIR", "web")
    if not fs.is_dir(web_dir) { panic(f"invalid WEB_DIR: {web_dir}") }
    let site = Site(
        web_dir=web_dir,
        examples_dir=env_or("EXAMPLES_DIR", f"{web_dir}/examples"),
        version=env_or("TYPHOON_VERSION", "dev"),
        static_cache={},
    )
    return http.serve(f"0.0.0.0:{port}", site)
}
```

`env_or` treats an empty environment variable (e.g., `WEB_DIR=`) as unset, and `main` verifies `fs.is_dir(web_dir)` before binding. Handlers import `Request`/`Response` from `std.http.proto` and `Handler`/`serve` from `std.http` (no `pub import` in `RFC-0005`). `http.serve` infers `H = Site` and monomorphizes the event loop directly around `Site.handle`.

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
    let date = proto.format_http_date(0)
    proto.format_response(out, proto.Response.text(200, "ok"), "HEAD", True, date)
    print(repr(out.decode().expect("utf-8")))
}
```

Expected output (`repr` renders exact CRLF bytes; `HEAD` preserves `Content-Length: 2` without the body):

```text
GET pkg/app.wasm application/wasm v=1 True
"HTTP/1.1 200 OK\r\nContent-Type: text/plain; charset=utf-8\r\nDate: Thu, 01 Jan 1970 00:00:00 GMT\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\n"
```

Compiling a minimal `server.ty` containing `import std.http` (with no additional calls) on `--target wasm` or in the playground fails at compile time via `RFC-0012` §4.6 #4:

```text
$ typhoon build --target wasm server.ty
error: `std.http` is only available on the native target
 --> server.ty:1:8
  |
1 | import std.http
  |        ^^^^^^^^ native-only standard library module
  |
  = help: `std.http` cannot run on WebAssembly; build a native binary with `typhoon build server.ty`
```

*(Programs with additional name-resolvable `std.http` calls—such as §3.2's `http.serve_static` and `http.serve`—also emit `= note: the program uses native-only items at 2 more places` per `RFC-0012` §4.6 #4.)*

## 4. Reference-level design

> Each rule is stated once, incorporating every accepted choice in §6–§8 (including Option **F1** for `JsonWriter.float()` / `field_float()`).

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
6. **Diagnostic note update** (`RFC-0012` §4.2 #2): Registering these three modules adds `std.http`, `std.http.proto`, and `std.json` (sorted) to the `available standard library modules` note on unknown `std.*` imports.

### 4.2 `std.json`: Streaming JSON Writer (`Targets::Both`)

#### 4.2.1 API surface

| Owner | Item / Method | Signature | Semantics |
|---|---|---|---|
| `std.json` | `quote` | `pub fn quote(s: str) -> str` | RFC 8259 quoted string literal for `s`. |
| `std.json` | `JsonWriter` | `pub struct JsonWriter` | Streaming compact writer; unstable internal fields `_buf: bytes`, `_frames: list<int>`, `_state: int`. |
| `JsonWriter` | `new` | `pub fn new() -> Self` | Empty writer expecting one root value. |
| `JsonWriter` | `begin_object`, `end_object` | `pub fn begin_object(self)`, `pub fn end_object(self)` | Write `{` (with `,` if needed) + push object frame / write `}` + pop frame. |
| `JsonWriter` | `begin_array`, `end_array` | `pub fn begin_array(self)`, `pub fn end_array(self)` | Write `[` (with `,` if needed) + push array frame / write `]` + pop frame. |
| `JsonWriter` | `key` | `pub fn key(self, name: str)` | Write `,` (if not first key), escaped `name`, and `:`; await value. |
| `JsonWriter` | `null`, `bool`, `int`, `str` | `pub fn null(self)`, `pub fn bool(self, v: bool)`, `pub fn int(self, v: int)`, `pub fn str(self, v: str)` | Write `null`, `true`/`false`, `f"{v}"`, or RFC 8259 quoted `v`. |
| `JsonWriter` | `float` | `pub fn float(self, v: float) -> Result<None, str>` | Checks state first (panics on misuse), then finiteness; `NaN`/`±inf` -> `Err("json: non-finite float")` with no mutation; else writes `f"{v}"` -> `Ok(None)` (§6.2, Option F1). |
| `JsonWriter` | `field_null`, `field_bool`, `field_int`, `field_str` | `pub fn field_null(self, k: str)`, `pub fn field_bool(self, k: str, v: bool)`, `pub fn field_int(self, k: str, v: int)`, `pub fn field_str(self, k: str, v: str)` | Equivalent to `self.key(k)` then the matching value method. |
| `JsonWriter` | `field_float` | `pub fn field_float(self, k: str, v: float) -> Result<None, str>` | Checks object-key state first (panics on misuse), then finiteness **before** emitting `,`/key so `Err` leaves `_buf` and state untouched. |
| `JsonWriter` | `to_bytes`, `to_str` | `pub fn to_bytes(self) -> bytes`, `pub fn to_str(self) -> str` | Panic unless root complete; `to_bytes` returns fresh copy `self._buf[:]` (no aliasing); `to_str` decodes UTF-8. |
| `JsonWriter` | `clear` | `pub fn clear(self)` | Calls `_buf.clear()` (keeps capacity), clears `_frames`, resets `_state`. |

#### 4.2.2 RFC 8259 escaping, numbers, state machine, and parity

1. **String escaping** (`quote`, `str`, `key`): Scans `raw = s.encode()` in one O(n) pass:
   - `0x22` (`"`) -> `\"`, `0x5C` (`\`) -> `\\`, `0x08` -> `\b`, `0x0C` -> `\f`, `0x0A` -> `\n`, `0x0D` -> `\r`, `0x09` -> `\t`, remaining `0x00..=0x1F` -> lowercase `\u00xx`.
   - All other ASCII bytes (`0x20..=0x7F`, including `/`, `<`, `>`, `&`) and multi-byte UTF-8 (`0x80..=0xFF`, valid by `RFC-0006` §4.6) pass verbatim.
   - Fast path: if no byte needs escaping (`b < 0x20 or b == 0x22 or b == 0x5C`), emit `"`, `_buf.extend(s)`, `"` with zero slice copies; otherwise flush maximal clean spans `raw[run:i]` via `extend` plus escapes.
2. **Numbers**:
   - `int`: `f"{v}"` (signed base-10, exact for all 64-bit `int`, matching `print`; JS callers needing > 53-bit precision encode as strings).
   - `float`: tests finiteness portably via `((v.to_bits() >> 52) & 0x7FF) == 0x7FF` (`RFC-0009` §4.7; arithmetic right shift + `0x7FF` mask catches `NaN`, `+inf`, `-inf` while passing all finite binary64 values including `-0.0`). Finite floats use `f"{v}"` (`format_float` in `crates/runtime/src/lib.rs`, identical on both backends per `docs/DESIGN.md` §4.3): always valid RFC 8259 §6 with `.` or `e` (`0.0`, `-0.0`, `1.0`, `1.5`, `1e+20`, `1e-05`).
3. **State machine panics** (exit 101; duplicate object keys are allowed, O(depth) memory, matching Rust `serde_json`'s streaming serializer):
   - Value method when expecting object key -> `json: expected object key`
   - Value method after root complete (`DONE`) -> `json: root value already written`
   - `key()` / `field_*()` when not expecting object key -> `json: key() requires an object awaiting a key`
   - `end_object()` outside object or right after `key()` -> `json: unexpected end_object()`
   - `end_array()` outside array -> `json: unexpected end_array()`
   - `to_str()` / `to_bytes()` before `DONE` -> `json: incomplete JSON document`
   - Note on `float()` after `key()`: because `float()` returns `Err` without changing state, swallowing `Err` after `w.key("k")` leaves the writer awaiting a value, so a following `w.end_object()` or `w.key(...)` panics. Prefer `w.field_float("k", v)` (which leaves the object in key-awaiting state on `Err`) or propagate `w.float(v)?`.
4. **Parity**: Compact UTF-8 (no extra whitespace or trailing newline), **byte-for-byte identical** across native, Node.js `--target wasm`, `wasmtime`, and the playground.

### 4.3 `std.http.proto`: Portable HTTP/1.1 Protocol, Paths, Date, and MIME (`Targets::Both`)

#### 4.3.1 API surface

| Owner | Item / Method | Signature / Fields |
|---|---|---|
| `std.http.proto` | Constants | `pub const MAX_HEADER_BYTES: int = 8192`; `pub const DEFAULT_MAX_BODY_BYTES: int = 65536`; `pub const MAX_HEADER_FIELDS: int = 100`. |
| `std.http.proto` | `Request` | `pub struct Request` — `method: str`, `target: str`, `path: str`, `query: str`, `version: str`, `headers: dict<str, str>`, `body: bytes`, `keep_alive: bool`. |
| `Request` | `header` | `pub fn header(self, name: str) -> str \| None` (`self.headers.get(name.lower())`). |
| `std.http.proto` | `Response` | `pub struct Response` — `status: int`, `headers: list<tuple<str, str>>`, `body: bytes`. |
| `Response` | Constructors & builder | `pub fn empty(status: int) -> Self`; `text(status: int, body: str) -> Self` (`text/plain; charset=utf-8`); `json(status: int, body: str) -> Self` (`application/json; charset=utf-8`); `bytes(status: int, content_type: str, body: bytes) -> Self` (no copy; `body` is borrowed read-only by `std.http` until written, §4.4.2 #4); `with_header(self, name: str, value: str) -> Self` (appends & returns `self`). |
| `std.http.proto` | `ParseError` | `pub struct ParseError` (`@derive(Eq, Repr)`) — `status: int` (`400`/`413`/`431`/`501`/`505`), `message: str`. |
| `std.http.proto` | `ParsedRequest` | `pub struct ParsedRequest` — `request: Request`, `consumed: int`. |
| `std.http.proto` | `parse_request` | `pub fn parse_request(buf: bytes, max_header_bytes: int = MAX_HEADER_BYTES, max_body_bytes: int = DEFAULT_MAX_BODY_BYTES, max_header_fields: int = MAX_HEADER_FIELDS) -> Result<ParsedRequest \| None, ParseError>` (`Ok(None)` = incomplete). |
| `std.http.proto` | `format_response_head` | `pub fn format_response_head(out: bytes, resp: Response, method: str, keep_alive: bool, date: str = "") -> bool` (appends status line + headers + `\r\n` into `out`; returns `True` iff `resp.body` should be sent). |
| `std.http.proto` | `format_response` | `pub fn format_response(out: bytes, resp: Response, method: str, keep_alive: bool, date: str = "")` (calls `format_response_head` and appends `resp.body` when it returns `True`). |
| `std.http.proto` | `format_http_date` | `pub fn format_http_date(unix_sec: int) -> str` (RFC 9110 §5.6.7 IMF-fixdate, e.g. `"Thu, 01 Jan 1970 00:00:00 GMT"`). |
| `std.http.proto` | `resolve_static_path` | `pub fn resolve_static_path(req_path: str) -> Result<str, ParseError>` (safe relative path or `Err(400)`). |
| `std.http.proto` | `mime_type`, `reason_phrase` | `pub fn mime_type(path: str) -> str`; `pub fn reason_phrase(status: int) -> str`. |

#### 4.3.2 Request parsing rules (`parse_request`)

1. **8 KiB header cap (`431`)**: Find `idx = buf.find("\r\n\r\n")`. If `idx == -1`: return `Err(431)` when `len(buf) >= max_header_bytes`, else `Ok(None)`. If `idx + 4 > max_header_bytes`, return `Err(431)`. Let `head_end = idx + 4`. *(See step 4 amendment for the per-request header field count cap.)*
2. **Strict CRLF & UTF-8 (`400`)**: Reject NUL (`0x00`), bare `\r`, or bare `\n` in `head = buf[:idx]` with `400` (RFC 9112 §2.2); require valid UTF-8 (`head.decode()`); split on `"\r\n"`.
3. **Request line**: Split `lines[0]` on single ASCII space `" "` -> must yield **exactly 3** parts (`400` otherwise):
   - `method`: non-empty RFC 9110 `tchar` token (`0-9 A-Z a-z !#$%&'*+-.^_`|~`); handlers enforce allowed methods with `405` + `Allow`.
   - `target`: non-empty printable ASCII `0x21..=0x7E` starting with `"/"` (origin-form); split at first `"?"` into percent-encoded `path` and `query` (`""` if absent).
   - `version`: `"HTTP/1.1"` or `"HTTP/1.0"`; any other `HTTP/<d>.<d>` -> `505`; anything else -> `400`.
4. **Headers**: *(Amended: At the start of step 4, before any `dict` insertion, `parse_request` enforces a per-request header field count cap via `max_header_fields: int = MAX_HEADER_FIELDS` (default `100`), counting every header line (`len(lines) - 1`, including duplicate names) and returning `Err(ParseError(status=431, message="request header fields too large"))` when `max_header_fields <= 0` or `field_count > max_header_fields`—matching `max_header_bytes <= 0` without panicking. This bounds worst-case unseeded-hash `dict` insertion cost per request; overall error precedence is therefore: byte limit `431` (step 1) → framing/UTF-8 `400` (step 2) → request-line `400`/`505` (step 3) → field-count limit `431` (start of step 4) → header syntax `400` (step 4).)* Each header line requires `":"`; `name` (before first `:`) must be a non-empty `tchar` token with no whitespace before `:` (RFC 9112 §5.1, rejects obs-fold -> `400`), stored ASCII-lowercased; `value` strips leading/trailing SP/HTAB and rejects CTL bytes (`< 0x20` except `0x09`, or `0x7F`) -> `400`. Duplicate `host` or duplicate `content-length` -> `400`; other duplicates join with `", "`.
5. **Mandatory `Host`**: `HTTP/1.1` requires non-empty `host` (`400` if absent/empty).
6. **Body framing**:
   - `transfer-encoding` present: `400` if `content-length` also present (RFC 9112 §6.3), else `501` (chunked request bodies out of scope in v1).
   - `content-length` present: must be non-empty ASCII digits `0`–`9` only (checked before `int.parse`, no sign/whitespace) and fit `int`, else `400`. If `> max_body_bytes`, return `413` immediately before buffering body bytes.
   - Let `total = head_end + content_length`. If `len(buf) < total`, return `Ok(None)`; else `body = buf[head_end:total]` (or `bytes()` when 0), `consumed = total`.
7. **Keep-alive**: Split lowercased `connection` header on `","` (OWS-trimmed): `HTTP/1.1` defaults `True` unless `"close"` appears; `HTTP/1.0` defaults `False` unless `"keep-alive"` appears and `"close"` does not.

*(Explicit HTTP/1.1 conformance deviations—origin-form only, no leading empty CRLF, `501` for `Transfer-Encoding`, `HTTP/1.2` -> `505`, minimal `Host` check—are recorded in §5 #6.)*

#### 4.3.3 Response serialization (`format_response_head`, `format_response`, `format_http_date`)

1. **Status & header validation**: `resp.status` MUST be in `200..=599` (final responses only; any value outside `200..=599` panics `http: invalid response status`). Every `(name, value)` in `resp.headers` must have a non-empty `tchar` `name` and no control bytes (`< 0x20` other than HTAB `0x09`, or `0x7F`, covering `\r`, `\n`, and NUL, per RFC 9110 §5.5), and `date` obeys the same value rule; violations panic `http: invalid response header`.
2. **Deterministic wire order & framing takeover**: Framework exclusively owns `Transfer-Encoding`, `Content-Length`, `Connection`, and (when `len(date) > 0`) `Date`—any matching caller header in `resp.headers` (case-insensitive) is **dropped** to prevent proxy desync (`Transfer-Encoding` + `Content-Length` conflict, RFC 9112 §6.3). *(In `std.http`, caller `Connection: close` is honored by setting `keep_alive = False` before serialization; §4.4.2 #3.)* Wire order:
   1. `HTTP/1.1 <status> <reason_phrase(status)>\r\n`
   2. Remaining caller headers from `resp.headers` in insertion order
   3. `Date: <date>\r\n` (when `len(date) > 0`)
   4. `Content-Length: <len(resp.body)>\r\n` (omitted for `204`/`304`; emitted with true `len(resp.body)` for `HEAD` and all other statuses)
   5. `Connection: keep-alive\r\n` or `Connection: close\r\n`, then `\r\n`
   `format_response_head` returns `False` for `method == "HEAD"`, `204`, `304`, or empty `resp.body`, else `True`. `format_response` appends `resp.body` when `format_response_head` returns `True`.
3. **`reason_phrase` & `format_http_date`**: `reason_phrase` maps `200`, `201`, `204`, `301`, `302`, `304`, `400`, `403`, `404`, `405`, `408`, `413`, `431`, `500`, `501`, `503`, `505` (standard phrases; `""` otherwise). `format_http_date(unix_sec)` formats RFC 9110 §5.6.7 IMF-fixdate (`"Day, DD Mon YYYY HH:MM:SS GMT"`) via pure-integer civil-from-days conversion (~30 lines, fulfilling `RFC-0010` §4.7 #7); `unix_sec < 0` or `> 253402300799` (outside years `1970..=9999`) panics `http: timestamp out of range`.

#### 4.3.4 Static path validation (`resolve_static_path`) and MIME table (`mime_type`)

1. **`resolve_static_path(req_path)`** (split first, decode once): (1) Require leading `"/"` (else `400`). (2) `"/"` -> `Ok("index.html")`. (3) Strip leading `"/"`; record `trailing_slash = raw.endswith("/")` and strip that single trailing `"/"` (`"/docs/"` -> `"docs"`, `"//"` -> `""`). (4) Split `raw` on `"/"` **before** percent-decoding. (5) For each segment: reject empty (`//`, `/a//b`) with `400`; percent-decode **once** (`%XX` needs two ASCII hex digits, `+` stays literal, `%00` -> `400`, `decoded.decode()` must be valid UTF-8, else `400`; `%252e%252e` yields literal `"%2e%2e"`); reject empty, `"."`, `".."`, any dot-prefixed segment (`decoded.startswith(".")`, blocking `.gitignore`/`.env`/`.DS_Store`), or any byte `< 0x20`, `== 0x7F`, `== 0x2F` (`/` from `%2F`), or `== 0x5C` (`\` from `%5C`) with `400`. (6) If `trailing_slash`, append `"index.html"`. (7) Return `Ok("/".join(segments))`.
2. **`mime_type(path)`** (lowercased extension after last `"."` in final segment): `.html`/`.htm` `text/html; charset=utf-8`; `.js`/`.mjs` `text/javascript; charset=utf-8`; `.css` `text/css; charset=utf-8`; `.wasm` `application/wasm`; `.json`/`.map` `application/json; charset=utf-8`; `.webmanifest` `application/manifest+json`; `.svg` `image/svg+xml`; `.png` `image/png`; `.jpg`/`.jpeg` `image/jpeg`; `.gif` `image/gif`; `.webp` `image/webp`; `.ico` `image/x-icon`; `.txt`/`.ty` `text/plain; charset=utf-8`; `.woff` `font/woff`; `.woff2` `font/woff2`; default `application/octet-stream`.

### 4.4 `std.http`: Native-Only HTTP/1.1 Server (`Targets::NativeOnly`)

#### 4.4.1 API surface

| Item | Signature | Semantics |
|---|---|---|
| `Handler` | `pub trait Handler { fn handle(self, req: proto.Request) -> proto.Response }` | Monomorphized handler trait. |
| `ServerConfig` | `pub struct ServerConfig` + `pub fn default() -> Self` | All fields carry defaults: `max_header_bytes=8192`, `max_body_bytes=65536`, `request_timeout_ms=10000`, `idle_timeout_ms=30000`, `drain_timeout_ms=1500`, `error_drain_ms=200`, `accept_backoff_ms=100`, `max_connections=1024`, `access_log=True`. |
| `serve`, `serve_with` | `pub fn serve<H: Handler>(addr: str, handler: H) -> Result<None, io.IoError>` (+ `config: ServerConfig`) | Calls `net.listen(addr)?` and delegates to `serve_listener`. |
| `serve_listener` | `pub fn serve_listener<H: Handler>(ln: net.TcpListener, handler: H, config: ServerConfig) -> Result<None, io.IoError>` | Runs event loop on an already-bound listener (installing `signal.catch_shutdown()`, enabling `"127.0.0.1:0"` + `local_addr()` tests and future `listen_with`), closing `ln` before returning `Ok(None)`. |
| `serve_static` | `pub fn serve_static(root_dir: str, req_path: str) -> proto.Response` | Panics on empty/NUL `root_dir`; validates `req_path` via `proto.resolve_static_path`, checks `fs.is_file`, reads via `fs.read_bytes` -> `200` (`mime_type`), `400`, or `404`. |

Non-positive `ServerConfig` limits (`max_header_bytes <= 0`, `max_body_bytes < 0`, `request_timeout_ms <= 0`, `idle_timeout_ms <= 0`, `drain_timeout_ms < 0`, `error_drain_ms < 0`, `accept_backoff_ms <= 0`, `max_connections <= 0`) panic before binding (`http: invalid ServerConfig`). Note that `serve*` installs process-wide shutdown signal handling via `signal.catch_shutdown()` (`RFC-0010` §4.5 #1).

#### 4.4.2 Event loop and connection state machine (`RFC-0013` integration)

`serve_listener` calls `signal.catch_shutdown()`, creates `p = net.poller()?`, calls `p.register_listener(ln, 0)?`, and maintains: `conns: dict<int, Conn>` (tokens `1, 2, ...`), `pending: set<int>` (tokens in `STATE_READING` with remaining userspace bytes in `read_buf`), `draining_count: int`, single listener flag `listening: bool = True` + `accept_resume_ns: int = 0`, coarse timer sweep interval `sweep_ns = min(1_000_000_000, min(idle_timeout_ns, request_timeout_ns))` + `next_sweep_ns = now + sweep_ns`, and per-second cached `Date` (`current_date()` checks `sec = time.time_ns() // 1_000_000_000`: if `0 <= sec <= 253402300799`, caches `proto.format_http_date(sec)` per second; otherwise returns `""` so an out-of-range host wall clock omits `Date` rather than panicking).

Private `Conn` fields: `stream: net.TcpStream`, `state: int` (`STATE_READING=0`, `STATE_WRITING=1`, `STATE_DRAINING=2`), `read_buf: bytes`, `eof_seen: bool`, `head_buf: bytes`, `head_off: int`, `body_buf: bytes | None`, `body_off: int`, `body_len: int`, `keep_alive: bool`, `close_with_drain: bool`, `last_active_ns: int`, `req_start_ns: int`, `drain_deadline_ns: int`, and log fields (`log_method`, `log_path`, `log_status`, `log_bytes`).

**Error policy & helpers**: Startup (`listen`, `poller`, initial `register_listener`) and `p.wait` errors propagate as `Err(IoError)`. Per-connection `p.register` or `p.modify` `Err` only closes that connection. `close_conn(tok)` pops `tok` from `conns`, calls `pending.discard(tok)`, decrements `draining_count` if `STATE_DRAINING`, and calls `stream.close()` (auto-detaching from `p`, `RFC-0013` §4.2 #3). `pause_listener()` calls `p.unregister(0)` and sets `listening = False` iff `listening`.

1. **`Poller.wait(wait_ms)` (O(1) per tick)**: `0` if `len(pending) > 0` (never block when userspace `read_buf` holds unparsed pipelined bytes; level-triggered `poll` only watches kernel state); `-1` if `len(conns) == 0 and listening and not closing` (0% idle CPU, wakes on connection or `SIGTERM` self-pipe, `RFC-0013` §4.6 #4); else `max(0, (earliest - now + 999_999) // 1_000_000)` over at most four O(1) timestamps: `next_sweep_ns`, `now + error_drain_ns` (if `draining_count > 0`), `accept_resume_ns` (if `not listening and not closing and len(conns) < max_connections`), and `shutdown_deadline_ns` (if `closing`). `p.wait` drains the signal pipe before returning `Ok([])`.
2. **`accept`, `max_connections`, & `EMFILE` backoff**: On token `0` readable (`listening and not closing`), loop: if `len(conns) >= max_connections`, `pause_listener()` and `break`; call `ln.accept()`:
   - `Err` + `would_block()`: `break` (transient `EINTR`/`ECONNABORTED`/Linux errors absorbed in `RFC-0013` §4.5 #3).
   - `Err` + `not would_block()` (`EMFILE`/`ENFILE`/`ENOBUFS`/`ENOMEM`): `eprint("http accept paused:", e.message())`, `accept_resume_ns = now + accept_backoff_ns`, `pause_listener()`, `break`.
   - `Ok(s)`: `p.register(s, seq, True, False)` (close `s` on `Err`), insert `Conn` in `STATE_READING`, `seq += 1`; if `len(conns) >= max_connections`, `pause_listener()` and `break`.
   - **Unified resume point** (once per tick after sweeps): if `not listening and not closing and len(conns) < max_connections and now >= accept_resume_ns`, call `p.register_listener(ln, 0)` -> `listening = True` on `Ok`, or `eprint` + re-arm `accept_resume_ns = now + accept_backoff_ns` on `Err`. (`stream.close()` never re-registers `ln`.)
3. **Reading, pipelining, & EOF (`STATE_READING`)**: First drain `pending` (snapshot `[t for t in pending]`, reset `pending = set()`), then handle `p.wait` events. On `ev.is_readable()`: if `len(read_buf) == 0`, set `req_start_ns = now`; call `stream.read_into(read_buf, 4096)` (strictly positive `4096`, avoiding `RFC-0013` §4.4 #1's panic). Ignore `would_block()`; close on other `Err`. On `Ok(0)` (EOF): set `eof_seen = True` and still parse any complete buffered requests before closing. On `Ok(n > 0)`: update `last_active_ns = now`. Parse loop (up to 16 requests/tick/connection):
   - `Ok(None)`: if `eof_seen`, `close_conn(tok)` and stop; else wait (`read_buf` bounded to `<= max_header_bytes + 4096` for headers, `<= head_end + max_body_bytes + 4096` for bodies).
   - `Err(err)` (`400`/`413`/`431`/`501`/`505`): serialize `Response.text(err.status, err.message)` (`keep_alive = False`, `close_with_drain = True`, log `- -`) and enter step 4.
   - `Ok(parsed)`: clear `read_buf` in O(1) if `consumed == len(read_buf)` else `read_buf = read_buf[consumed:]`; `resp = handler.handle(req)`; `handler_close =` whether any `(k, v)` in `resp.headers` with `k.lower() == "connection"` contains `"close"` among its comma-separated, OWS-trimmed, ASCII-lowercased tokens; `keep = req.keep_alive and not closing and not handler_close and not (eof_seen and len(read_buf) == 0)`; `head_buf.clear()`; `send_body = proto.format_response_head(head_buf, resp, req.method, keep, current_date())`; `head_off = 0`; if `send_body and len(resp.body) <= 4096`: coalesce `head_buf.extend(resp.body)`, `body_buf = None`, `body_len = 0`; else if `send_body`: `body_buf = resp.body`, `body_len = len(resp.body)`; else: `body_buf = None`, `body_len = 0`; `body_off = 0`; `keep_alive = keep`; `close_with_drain = (not keep and len(read_buf) > 0)`; record log fields (`bytes = len(resp.body)` if `send_body` else `0`); enter step 4.
   - If step 4 completes synchronously with `keep` and `len(read_buf) > 0`: reset `req_start_ns = time.monotonic_ns()` and continue; if the 16-request cap is hit with `len(read_buf) > 0`, `pending.add(tok)` and break (`wait_ms = 0` next tick).
4. **Coalesced small writes & two-phase zero-copy large writes (`STATE_WRITING`)**: Flush `head_buf` from `head_off` via `write_from`. Small responses (body ≤ 4 KiB, coalesced into `head_buf`) typically finish in **one** `write_from` syscall with zero `p.modify` calls. For larger responses (`body_buf is not None`, > 4 KiB), once `head_off >= len(head_buf)`, flush `body_buf` directly from `body_off` via `write_from` (**zero copy**, keeping per-connection buffers tiny across multi-MB `.wasm` downloads; 50 KB static files typically finish in two or a few syscalls depending on socket send-buffer size). **Borrow & length guard**: handlers MUST NOT mutate `resp.body` while the response is in flight (shared read-only caches like `dict<str, bytes>` are safe); before **every** `write_from(body_buf, body_off)`, verify `len(body_buf) == body_len`—on mismatch, immediately call `close_conn(tok)` without panicking and without writing bytes beyond `Content-Length`. Update `last_active_ns` on progress; `close_conn(tok)` on non-`would_block` `Err`. On partial write / `would_block`, set `STATE_WRITING` and `p.modify(tok, False, True)` (close on `Err`), resuming on `ev.is_writable()`. On completion: `body_buf = None`, `body_len = 0`, emit access log (§4.4.4), then: if `close_with_drain`, enter step 5; else if `not keep_alive` or (`eof_seen` and `len(read_buf) == 0`) or `closing`, `close_conn(tok)`; else `head_buf.clear()`, `head_off = 0`, restore `STATE_READING` + `p.modify(tok, True, False)` if needed, and if `len(read_buf) > 0`, reset `req_start_ns = now` and `pending.add(tok)`.
5. **Reliable error & close drain (`STATE_DRAINING`, `RFC-0013` §4.4 #4, §4.10)**: Prevents TCP `RST` from dropping `400`/`408`/`413`/`431` or `Connection: close` responses with unread peer bytes (RFC 9112 §9.6): (1) `p.modify(tok, True, False)` **first** (prevents Linux post-`SHUT_WR` `POLLOUT` spin; close on `Err`); (2) `stream.shutdown_write()` (close on `Err`); (3) set `STATE_DRAINING`, `draining_count += 1`, `drain_deadline_ns = now + error_drain_ns` (200 ms); (4) on `ev.is_readable()`, drain into a 4 KiB scratch buffer via `read_into(drain_buf, 4096)` until `Ok(0)`, non-`would_block` `Err`, or `drain_deadline_ns`, then `close_conn(tok)`.
6. **Coarse timeout sweep (`request_timeout_ms` 10 s & `idle_timeout_ms` 30 s)**: Runs only when `now >= next_sweep_ns` (`next_sweep_ns = now + sweep_ns`, 1 s in production; O(1) per request tick) or when `draining_count > 0` and `error_drain_ms` elapsed:
   - `STATE_READING` with `len(read_buf) > 0` and `now - req_start_ns >= request_timeout_ns` (covers **entire request receipt**—both headers and body—from the first byte of the request, preventing both slow-header and slow-body slowloris): `pending.discard(tok)`, format `408 Request Timeout` (`keep_alive = False`, `close_with_drain = True`, log `- - 408`), enter step 4 (bounded by `error_drain_ms` drain).
   - `STATE_READING`/`STATE_WRITING` with `now - last_active_ns >= idle_timeout_ns`: `close_conn(tok)`.
   - `STATE_DRAINING` with `now >= drain_deadline_ns`: `close_conn(tok)`.
7. **Graceful shutdown (`SIGTERM`/`SIGINT`)**: When `not closing and signal.shutdown_requested()`: set `closing = True`, `shutdown_deadline_ns = now + drain_timeout_ns` (1500 ms, leaving 500 ms margin inside 2 s `docker stop`), `pause_listener()`, `ln.close()`. Because `RFC-0013` §4.6 #3 returns `Ok([])` on a signal wake without reporting other ready fds, before closing `STATE_READING` connections with `len(read_buf) == 0`, issue one non-blocking `stream.read_into(read_buf, 4096)` on each: `Ok(n > 0)` marks it **in-flight** (`req_start_ns = now`, `last_active_ns = now`, `keep_alive = False`, `pending.add(tok)` -> dispatched next tick with `wait_ms = 0` and `Connection: close`); `Err` or `Ok(0)` closes it via `close_conn(tok)`. Exit when `len(conns) == 0` or `now >= shutdown_deadline_ns`, close remaining sockets, `ln.close()`, `p.close()`, return `Ok(None)` -> exit **0**. (Second signal exits 143/130, `RFC-0010` §4.5 #3.)

#### 4.4.3 Static files (`serve_static`), `root_dir`, symlinks, and caching

- **`root_dir` validation**: `serve_static(root_dir, req_path)` panics `http: empty root_dir` if `len(root_dir) == 0` or `"\0" in root_dir`. Trims trailing `"/"` while `len(root) > 1 and root.endswith("/")`; joins as `f"/{rel}"` when `root == "/"` and `f"{root}/{rel}"` otherwise.
- **Read path & caching**: Validates via `proto.resolve_static_path`, checks `fs.is_file(full)` (`404` if `False`), reads via `fs.read_bytes(full)` (`404` on `Err`), returns `Response.bytes(200, proto.mime_type(rel), data)`. Stateless (no mutable module globals, `docs/DESIGN.md` §3.3); production servers cache `dict<str, bytes>` in their `Handler` struct (§3.2) for zero-copy socket writes (§4.4.2 #4).
- **Deployment & symlinks**: `resolve_static_path` rejects dot-prefixed segments; container images should serve only built static artifacts (excluding scripts like `build.sh`). Because `std.fs` (`RFC-0010` §4.9 #5) lacks `realpath`/`lstat`, `serve_static` assumes no symlinks under `root_dir` escape `root_dir`.

#### 4.4.4 Access logging

When `config.access_log` is `True`, `std.http` writes one unbuffered line per completed response to stderr via `RFC-0010` `eprint`:

```text
<method> <path> <status> <bytes> <duration_ms>ms
```

Examples: `GET /healthz 200 2 0.1ms`, `GET /pkg/typhoon_playground_bg.wasm 200 184320 1.4ms`, `POST /healthz 405 0 0.0ms`, `- - 431 25 0.2ms`, `- - 408 15 10000.2ms`. Unparsed protocol errors and request timeouts log `- -`; parsed paths are guaranteed printable ASCII `0x21..=0x7E` (no log-line injection). `<duration_ms>` formats `float(time.monotonic_ns() - req_start_ns) / 1_000_000.0` with `:.1f`. Connections aborted by the peer before response write completes emit no line (§5 #5). Because `eprint` issues one unbuffered `write(2)` (`RFC-0010` §4.2 #1–#2), lines appear in `docker logs` well within 1 s.

### 4.5 Alignment with `H2` / `H3` web backend criteria

| `docs/DESIGN.md` §8 (`H2` / `H3`) criterion | Supporting mechanism | Verification |
|---|---|---|
| Static files (`web/` incl. `.wasm`), `/healthz`, `/api/examples`, `/api/examples/<name>`, `/api/version` | `Handler`, `Request`/`Response`, `JsonWriter`, `resolve_static_path`, `mime_type`, `serve_static`, `fs.*` | Golden + `driver/tests/std_http.rs` + `H3` browser/sha256 |
| Stderr access log ≤ 1 s in `docker logs` | Unbuffered `eprint` (§4.4.4) | `driver/tests/std_http.rs` + `H3` container log check |
| Single-thread `poll` library; multi-process/replica scaling; TLS at reverse proxy | `std.http` over `RFC-0013` `std.net`; zero language changes | Source `std` (`crates/std-sources`) |
| Robustness (404/405/400/408/413/431, traversal, slow clients, 10 s request & 30 s idle timeout) | `parse_request`, `resolve_static_path`, `STATE_DRAINING`, `Poller`, coarse sweep | Golden (`std.http.proto`) + `driver/tests/std_http.rs` |
| Load & soak (`--cpus=1`: 50 conc. × 30 s `/healthz` ≥ 3,000 rps p99 ≤ 20 ms, 50 KB ≥ 1,000 rps p99 ≤ 50 ms, 0 err; 1 h × 50 rps flat RSS ≤ 64 MB; 500 idle p99) | Monomorphized `serve<H>`, zero-copy `write_from`, cached `Date`, coarse sweep, `dict<str, bytes>` cache, `RFC-0013` `TCP_NODELAY`/`backlog=128` | **Empirical in `H3`**: load generator outside server `--cpus=1` container, keep-alive + warm-up; flat RSS = no upward drift over 5-min cgroup samples & peak ≤ 64 MB |
| Distroless ≤ 40 MB; ready ≤ 1 s; `docker stop` ≤ 2 s exit 0 with in-flight drain | Embedded `std`, `catch_shutdown`, `RFC-0013` self-pipe, kernel pre-read + `drain_timeout_ms=1500` | `driver/tests/std_http.rs` `SIGTERM` + `H3` Docker CI |

### 4.6 Zero-diff invariant, binary size, and costs

1. **Zero diff & zero runtime ABI**: Non-importing programs emit **byte-identical** LLVM IR and user `.wasm` (`RFC-0012` §4.8 #3); zero new `libtyphoon_runtime.a` exports, `typhoon_rt.wasm` +0 B (unchanged exports/bodies), zero new host imports or `loader.js`/`web/` changes.
2. **Expected scale & costs** (measured at implementation, §7): `std/json.ty` ~250–350 lines (~10 KiB), `std/http/proto.ty` ~420–560 lines (~18 KiB), `std/http.ty` ~480–650 lines (~22 KiB) — ~1,150–1,560 lines (~45–58 KiB raw, ~13–18 KiB gzipped in `typhoon` and `typhoon_playground_bg.wasm`); a few ms front-end parse time when imported (0 ms otherwise); ~5–12 KiB user `.wasm` for `std.json` and ~10–20 KiB for `std.http.proto` without DCE (`RFC-0012` §4.8 #4); ~15–35 µs estimated CPU per `/healthz` keep-alive (`RFC-0013` §4.9 #4) with O(1) timer work, 0 allocations for cached `Date`, and zero body copy for cached static files.

### 4.7 Testing and verification

1. **Milestone & existing diagnostics**: New golden cases carry `CURRENT_MILESTONE` (or raise it) with **`0 ignored`** (`RFC-0012` §4.9 #3). Update existing unknown-`std` golden tests (`tests/fail/std_import_unknown_module.ty`, `tests/fail/module_std`) whose `available standard library modules` note now includes `std.http`, `std.http.proto`, `std.json` (§4.1 #6).
2. **`RFC-0012` workspace invariants**: Bijection, zero warnings/errors, disjointness with virtual `std`, one-meaning-per-path, no `extern`/`fn main`, definition-checked generics, and valid wasm emission for `std.json` and `std.http.proto`.
3. **Dual-backend golden (`tests/run/`, native + `wasmtime` byte-identical)**:
   - **`std.json`**: §3.1; all RFC 8259 escapes (`"`, `\`, `\x08`, `\x0c`, `\n`, `\r`, `\t`, `\x00`..`\x1f` lowercase `\u00xx`); UTF-8 passthrough (`café`, CJK, emoji, `/`); 64-bit `int` extremes; finite floats (`0.0`, `-0.0`, `1.0`, `1e+20`, `1e-05`); `NaN`/`±inf` `Err` without mutation (incl. `field_float` keeping object valid and `key()` + swallowed `float()` panicking on `end_object()`); `clear()` & `to_bytes()` non-aliasing; all six misuse panics (§4.2.2 #3, `# exit: 101`, `# stderr-exact:`).
   - **`std.http.proto`**: `GET`/`HEAD`/`POST` + `Content-Length`, HTTP/1.1 & 1.0 keep-alive/close, pipelined `consumed`, query split, `req.header()`, repeated headers; incomplete `Ok(None)`; 8192-byte OK vs. 8193-byte `431`; missing/dup `Host` (`400`), dup/invalid `Content-Length` (`400`), oversized `Content-Length` (`413`), `Transfer-Encoding` (`501`) and `TE`+`CL` (`400`), bare `\n`/obs-fold/space-before-`:` (`400`), `HTTP/2.0` (`505`), malformed request line (`400`); `format_response_head`/`format_response` (caller-before-framework header order, dropping caller `TE`/`CL`/`Connection`, `Date`, `HEAD`, `204`/`304`, `405`+`Allow`, status `< 200`/`> 599` panic, CTL/CR/LF panic); `format_http_date` (epoch `0`, `2000-02-29`, `2026-12-13`, `2100-03-01`); `resolve_static_path` (`/`, `/sub/`, UTF-8, `%252e%252e` -> literal `%2e%2e`, rejecting `..`/`%2e%2e`/`%2F`/`%2f`/`.`/`/.gitignore`/`//`/`\`/`%5c`/`%00`/`%ZZ`/bad UTF-8); `mime_type` (`.wasm`, `.html`, `.js`, `.css`, `.json`, `.map`, `.webmanifest`, `.svg`, `.png`, `.ty`, `.woff`, `.woff2`, `.WASM`, none).
4. **Native-only & negative golden**: `tests/run/` (`# wasm: error only available on the native target`) for direct/indirect `std.http` imports and `serve_static("", "/x")` panic (`# exit: 101`); `tests/fail/` for non-`Handler` passed to `http.serve`, unknown items, invalid method calls.
5. **Driver integration (`crates/driver/tests/std_http.rs`)**: Uses `net.listen("127.0.0.1:0")` + `local_addr()` + `http.serve_listener` (hard ≤ 5 s timeout): 50 concurrent requests, keep-alive, `HEAD`, `Date`, handler `Connection: close`; **pipelining & EOF** (20 pipelined requests -> 20 responses; pipelined requests + client FIN -> all buffered responses delivered); `404`/`405`(+`Allow`)/`400`/`431` (intact without `RST` while client writes)/`413`/`501`/traversal (`..`, `%2e%2e`, `%2f`, `/.gitignore`); **slow-client & slowloris isolation** (silent socket, slow-header trickler, and complete-header + large `Content-Length` slow-body trickler with `request_timeout_ms=200` -> `408` and close while `/healthz` stays fast; idle close with `idle_timeout_ms=300`); **large writes & body mutation guard** (multi-MB two-phase partial write to slow reader; handler reusing/mutating the same > 4 KiB `bytes` buffer mid-write -> server does not panic, closes only the affected connection, never writes beyond `Content-Length`); static files (`/`/`index.html`/`.wasm`/sha256); stderr access logs ≤ 1 s; **`SIGTERM`** draining both (a) slow-writing response and (b) kernel-buffered unread request on keep-alive -> `Connection: close`, exit `0` ≤ 2 s.
6. **CI gate**: `fmt`, `clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (`0 ignored`, Linux + macOS), `cargo build -p typhoon-playground --target wasm32-unknown-unknown`, zero diff on IR/WAT snapshots and `typhoon_rt.wasm`, `web/build.sh`, `bench/compile_time.py --check`.

### 4.8 Self-hosting reuse and forward-compatible evolution

1. **Self-hosting (`B2`–`B5`)**: `std.json` serves structured compiler diagnostics, AST/HIR/metrics dumps, and `examples/index.json`; `std.http.proto` exercises pure-Typhoon scanning reusable in `B2`–`B3`.
2. **Additive evolution & struct compatibility**:
   - **`enum`/`match` (`RFC-0008`, `B1`) & reflection (`B1` / a later RFC)**: `std.json` can add `JsonValue`, `json.parse`, `json.encode`, and `@derive(ToJson)` writing straight into `JsonWriter` (Option **F1** aligns `float()` with fallible `ToJson`); `std.http.proto` can add typed enums via new functions without changing existing signatures.
   - **Struct fields**: Every `ServerConfig` field has (and future fields will have) a constant default so `ServerConfig(...)` / `ServerConfig.default()` stay compatible. Direct keyword construction of `Request(...)` or `ParsedRequest(...)` is **not** forward-compatible if fields are added; construct `Response` via `empty`/`text`/`json`/`bytes`.
   - **Private fields (`RFC-0005` §4.9) & `pub import` (a later RFC)**: Privatizing `JsonWriter._*` and optionally re-exporting `std.http.proto` types from `std.http` are both purely additive.

### 4.9 Documentation updates upon acceptance

Update `docs/DESIGN.md` §4.6 (list `std.json`, `std.http.proto`, `std.http` on implementation) and §8 (`H2` row: link `RFC-0014`). No accepted RFC decisions are superseded.

### 4.10 Future possibilities

All additive: JSON parsing & `JsonValue` (`RFC-0008`); `@derive(ToJson)` via compile-time reflection; HTTP client (`std.http.client`); chunked request/response bodies & streaming file responses; `realpath`/`O_NOFOLLOW` symlink hardening; `ETag`/`If-None-Match`/`Range` headers; private struct fields & `pub import`; `codegen-wasm` function-level DCE; per-thread HTTP workers in `M6`.

## 5. Drawbacks

1. **Two imports for HTTP servers**: Without `pub import` (`RFC-0005`), servers import `Request`/`Response` from `std.http.proto` and `Handler`/`serve` from `std.http` (§6.4).
2. **Write-only JSON boilerplate**: Imperative `JsonWriter` calls until `@derive(ToJson)` lands; no JSON parser in v1.
3. **Whole-file static reads & symlink assumption**: `serve_static` loads whole files via `fs.read_bytes` (suited to multi-MB web assets, not multi-GB downloads) and assumes no escaping symlinks under `root_dir` until `std.fs` adds `realpath`/`lstat`.
4. **Convention-only encapsulation on `JsonWriter`**: `_`-prefixed fields are not compiler-enforced private yet (`RFC-0012` §4.4 #3).
5. **Single-threaded process model & operational caveats**: A slow synchronous `Handler.handle` stalls other connections on that worker; a panic inside `Handler.handle` terminates the worker process with exit code 101 (`docs/DESIGN.md` §4.3); a full/stalled stderr pipe blocks `eprint` (`RFC-0010` §4.2 #9); peer-aborted writes before completion emit no access-log line; and large (`> 4 KiB`) `Response.body` buffers are borrowed read-only until written—the `body_len` guard detects length changes and aborts that connection, whereas same-length in-place mutation transmits the modified bytes while preserving exact `Content-Length` framing and never panicking (§4.4.2 #4). Scale via multiple processes/replicas behind a reverse proxy.
6. **Documented HTTP/1.1 & static path limitations (v1)**: Origin-form targets only (`absolute-form` returns `400`, deviating from RFC 9112 §3.2.2); leading empty CRLF before request line returns `400` (RFC 9112 §2.2 SHOULD ignore); `Transfer-Encoding` returns `501` unconditionally rather than distinguishing non-`chunked` final coding as `400` (RFC 9112 §6.3 #4) and chunked request bodies are unsupported (RFC 9112 §7.1); `Host` checks non-empty/single/no-CTL rather than full URI-host syntax; `HTTP/1.x` (`x >= 2`) returns `505` rather than treating as `HTTP/1.1` (RFC 9110 §2.5); TLS and HTTP/2 terminate at a reverse proxy; and `resolve_static_path`'s dot-prefix rule also rejects `/.well-known/` paths (handled at the reverse proxy or by an explicit handler route if needed).
7. **Wasm binary size without DCE**: Importing `std.json` or `std.http.proto` emits all its non-generic functions into user `.wasm` until `codegen-wasm` adds DCE (`RFC-0012` §4.8 #4).

## 6. Alternatives

All design choices in §6.1–§6.6 are accepted (*Chosen*).

### 6.1 `std.json` API shape *(Chosen)*

- **J1 *(Chosen)*: Write-only streaming `JsonWriter` + `json.quote`** (§4.2). Zero value-tree allocation, needs no `enum`, composes with future `@derive(ToJson)`.
- **J2: `int`-tagged `JsonValue` struct + `encode`**. Pre-`enum` makeshift that becomes breaking debt once `RFC-0008` lands and allocates trees per response.
- **J3: Add JSON parsing now**. Outside `H2`/`H3` scope and premature before `RFC-0008` `enum` + `match`.

### 6.2 `JsonWriter` behavior on `NaN` and `±inf` *(Chosen — Question 1, §7)*

RFC 8259 §6 forbids `NaN` and `Infinity` tokens. Mainstream comparisons:

| Language / Library | Behavior on `NaN` / `±inf` | Notes |
|---|---|---|
| **Go `encoding/json`** | Returns `error` (`json: unsupported value: NaN`/`+Inf`) | Strictly RFC 8259; fails cleanly without crashing the server. |
| **Rust `serde_json`** | `to_string` serializes non-finite `f64` as `null`; `Number::from_f64` returns `None` | Valid RFC 8259, though `to_string` silently turns numeric errors into `null` unless validated via `Number::from_f64`. |
| **Python `json.dumps`** | Emits non-standard `NaN`/`Infinity` by default; `allow_nan=False` raises `ValueError` | Non-RFC-8259 default breaks strict parsers (JS `JSON.parse`, Go, Rust). |
| **JavaScript `JSON.stringify`** | Silently emits `null` | Valid RFC 8259, but hides numeric anomalies. |

Options for `JsonWriter.float()` and `field_float()`:
- **F1 *(Chosen)*: Return `Result<None, str>` (`Err("json: non-finite float")`, no writer mutation)**. Matches Go `encoding/json` and Python `allow_nan=False`, prevents panicking a single-process server (exit 101), and aligns with fallible `ToJson`. Trade-off: `?`/handling on float writes (`int`/`str`/`bool`/`null` stay infallible), and swallowing `Err` after `w.key("k")` leaves the writer awaiting a value so a subsequent `w.end_object()` panics (use `field_float` or `?` to avoid this, §4.2.2 #3).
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

The question below was resolved on 2026-12-13 (see §8; trade-offs in §6):

1. **`JsonWriter` behavior on `NaN` and `±inf` (§6.2)**: **F1 (Recommended, accepted)** `float()` and `field_float()` return `Result<None, str>` (`Err("json: non-finite float")`) without mutating writer state vs. **F2** panic (exit 101) vs. **F3** emit `null`.

**To verify during implementation.** Measure and report in the implementation PR (and `H3` benchmarks); any contradiction reopens the corresponding detail:
1. Binary, playground (`web/build.sh`), and user `.wasm` size deltas; `bench/compile_time.py --check`; zero diff on IR/WAT snapshots and `typhoon_rt.wasm` (§4.6).
2. Linux and macOS network edge cases in `crates/driver/tests/std_http.rs`: 20-request pipelining + EOF draining, `431` without `RST`, `408` slow-header & slow-body request timeout, in-flight `body` mutation guard, `EMFILE` backoff, and `SIGTERM` kernel-buffered in-flight drain (§4.7 #5).
3. Empirical `H3` single-core container load, 1 h × 50 rps soak RSS, distroless image size, startup readiness, and `docker stop` exit time (§4.5).

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | 2026-12-13 |
| **Status** | Accepted |
| **Outcome** | Accepted with **Option F1** for Question 1: `JsonWriter.float()` and `field_float()` return `Result<None, str>` (`Err("json: non-finite float")`) without mutating writer state (§6.2). All choices in §4 and §6 stand as written—including portable `std.http.proto` (`Targets::Both`) vs. native-only `std.http` (`Targets::NativeOnly`), full-request `request_timeout_ms = 10000` (`408` + drain), and library-formatted HTTP `Date` headers. |
| **Decision rationale** | Approved with Option F1 for Question 1 because returning `Result<None, str>` prevents unchecked floats from panicking a single-process HTTP server, obeys strict RFC 8259 (as in Go `encoding/json` and Python `allow_nan=False`), and aligns with a future fallible `@derive(ToJson)` trait without silently turning numeric anomalies into `null`. Splitting `std.http.proto` (`Targets::Both`) enables dual-backend golden and playground coverage under `RFC-0012`; `request_timeout_ms` defends both header and body phases against slowloris; and `proto.format_http_date` with per-second caching fulfills `RFC-0010` §4.7 #7 and RFC 9110 §6.6.1. The items under *To verify during implementation* in §7 remain open for the implementation PR and `H3` benchmarks. |
