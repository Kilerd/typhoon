//! End-to-end integration tests for RFC-0014 `std.http` (§4.7 #5, §7 #2):
//! concurrency, keep-alive, `HEAD`, `Date`, handler `Connection: close`,
//! static files, stderr access logs, 20-request pipelining + EOF draining,
//! protocol errors (`400`/`413`/`431` without `RST`/`501`) + traversal,
//! slow-client & slowloris (`408` header/body + idle timeout) isolation,
//! multi-MB two-phase partial writes + in-flight body mutation guard,
//! `EMFILE` backoff + recovery, and `SIGTERM` graceful draining of both a
//! slow-writing response and a kernel-buffered unread keep-alive request.

#![cfg(unix)]

mod common;

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use common::Scratch;
use common::proc::{
    KillOnDrop, compile_native, recv_line, set_rcvbuf, spawn_line_reader,
    spawn_with_default_signals,
};

const HARD_TIMEOUT: Duration = Duration::from_secs(5);
const LARGE_LEN: usize = 4 * 1024 * 1024;

const TEST_SERVER_SRC: &str = r#"
import std.env
import std.http
import std.http.proto
import std.http.proto.Request
import std.http.proto.Response
import std.io
import std.json
import std.net

struct App {
    web_dir: str
    large_buf: bytes
    shared_buf: bytes
}

fn make_blob(fill: int, size: int) -> bytes {
    let chunk = bytes()
    let mut i = 0
    while i < 1024 {
        chunk.append(fill)
        i += 1
    }
    let out = bytes()
    let mut k = 0
    while k < size // 1024 {
        out.extend(chunk)
        k += 1
    }
    return out
}

fn env_int(name: str, fallback: int) -> int {
    let v = env.get(name)
    if v is not None {
        let parsed = int.parse(v)
        if parsed is Ok {
            return parsed
        }
    }
    return fallback
}

impl http.Handler for App {
    fn handle(self, req: Request) -> Response {
        if req.path == "/echo" {
            if req.method != "POST" {
                return Response.empty(405).with_header("Allow", "POST")
            }
            return Response.bytes(200, "application/octet-stream", req.body)
        }
        if req.method != "GET" and req.method != "HEAD" {
            return Response.empty(405).with_header("Allow", "GET, HEAD")
        }
        if req.path == "/healthz" {
            return Response.text(200, "ok")
        }
        if req.path == "/close" {
            return Response.text(200, "bye").with_header("Connection", "close")
        }
        if req.path == "/api/json" {
            let w = json.JsonWriter.new()
            w.begin_object()
            w.field_str("status", "ok")
            w.end_object()
            return Response.json(200, w.to_str())
        }
        if req.path == "/large" {
            return Response.bytes(200, "application/octet-stream", self.large_buf)
        }
        if req.path == "/mut_large" {
            return Response.bytes(200, "application/octet-stream", self.shared_buf)
        }
        if req.path == "/shrink_shared" {
            self.shared_buf.clear()
            self.shared_buf.extend("short")
            return Response.text(200, "mutated")
        }
        return http.serve_static(self.web_dir, req.path)
    }
}

fn main() -> Result<None, io.IoError> {
    let web_dir = env.get("WEB_DIR")
    let mut root = "."
    if web_dir is not None {
        root = web_dir
    }
    let want_large = env_int("ALLOC_LARGE", 0)
    let mut large_buf = bytes()
    let mut shared_buf = bytes()
    if want_large != 0 {
        large_buf = make_blob(ord("L"), 4194304)
        shared_buf = make_blob(ord("M"), 4194304)
    }
    let cfg = http.ServerConfig(
        max_header_bytes=env_int("MAX_HEADER_BYTES", 8192),
        max_body_bytes=env_int("MAX_BODY_BYTES", 65536),
        request_timeout_ms=env_int("REQUEST_TIMEOUT_MS", 10000),
        idle_timeout_ms=env_int("IDLE_TIMEOUT_MS", 30000),
        drain_timeout_ms=env_int("DRAIN_TIMEOUT_MS", 1500),
        error_drain_ms=env_int("ERROR_DRAIN_MS", 200),
        accept_backoff_ms=env_int("ACCEPT_BACKOFF_MS", 100),
        max_connections=env_int("MAX_CONNECTIONS", 1024),
        access_log=env_int("ACCESS_LOG", 1) != 0,
    )
    let ln = net.listen("127.0.0.1:0")?
    print(ln.local_addr()?)
    io.flush()
    let app = App(web_dir=root, large_buf=large_buf, shared_buf=shared_buf)
    return http.serve_listener(ln, app, cfg)
}
"#;

struct RunningServer {
    child: KillOnDrop,
    addr: String,
    err_rx: mpsc::Receiver<String>,
}

impl RunningServer {
    fn pid(&self) -> libc::pid_t {
        self.child.child.id() as libc::pid_t
    }

    fn stop_and_wait(&mut self) -> std::process::ExitStatus {
        let pid = self.pid();
        // SAFETY: `pid` is the live child process spawned by this test.
        let _ = unsafe { libc::kill(pid, libc::SIGTERM) };
        self.child.wait_within(Duration::from_secs(2))
    }
}

fn start_server(bin: &Path, envs: &[(&str, &str)], nofile_limit: Option<u64>) -> RunningServer {
    let mut cmd = Command::new(bin);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for &(k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = spawn_with_default_signals(&mut cmd, nofile_limit);
    let out_rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));
    let err_rx = spawn_line_reader(child.child.stderr.take().expect("piped stderr"));
    let addr = recv_line(&out_rx, HARD_TIMEOUT, "local_addr")
        .trim()
        .to_string();
    RunningServer {
        child,
        addr,
        err_rx,
    }
}

fn connect(addr: &str) -> TcpStream {
    let s = TcpStream::connect(addr).expect("connect to test server");
    s.set_read_timeout(Some(HARD_TIMEOUT))
        .expect("set read timeout");
    s.set_write_timeout(Some(HARD_TIMEOUT))
        .expect("set write timeout");
    s
}

fn spawn_trickler(mut writer: TcpStream, byte: u8, count: usize, interval: Duration) {
    std::thread::spawn(move || {
        for _ in 0..count {
            std::thread::sleep(interval);
            if writer.write_all(&[byte]).is_err() {
                break;
            }
        }
    });
}

struct RawResp {
    status: u16,
    head: String,
    body: Vec<u8>,
}

fn read_response(reader: &mut BufReader<TcpStream>, is_head: bool) -> RawResp {
    let mut head_bytes = Vec::new();
    loop {
        let mut line = Vec::new();
        let n = reader
            .read_until(b'\n', &mut line)
            .expect("read header line");
        assert!(n > 0, "unexpected EOF while reading response headers");
        head_bytes.extend_from_slice(&line);
        if line == b"\r\n" {
            break;
        }
    }
    let head = String::from_utf8(head_bytes).expect("response headers utf-8");
    let first = head.lines().next().expect("status line");
    let status: u16 = first
        .split_whitespace()
        .nth(1)
        .expect("status code")
        .parse()
        .expect("numeric status");
    let content_len: usize = head
        .lines()
        .skip(1)
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().expect("valid content-length"))
        })
        .unwrap_or(0);
    let mut body = Vec::new();
    if !is_head && status != 204 && status != 304 && content_len > 0 {
        body.resize(content_len, 0);
        reader.read_exact(&mut body).expect("read response body");
    }
    RawResp { status, head, body }
}

fn send_one(addr: &str, req: &str, is_head: bool) -> RawResp {
    let mut s = connect(addr);
    s.write_all(req.as_bytes()).expect("write request");
    let mut r = BufReader::new(s);
    read_response(&mut r, is_head)
}

fn setup_web_dir(scratch: &Scratch) -> (String, Vec<u8>) {
    let web = scratch.join("web");
    std::fs::create_dir_all(web.join("pkg")).expect("create web/pkg");
    std::fs::write(web.join("index.html"), b"<h1>typhoon</h1>").expect("write index.html");
    let mut wasm_bytes = vec![0x00, b'a', b's', b'm', 0x01, 0x00, 0x00, 0x00];
    for i in 0..4096u32 {
        wasm_bytes.push((i % 251) as u8);
    }
    std::fs::write(web.join("pkg/app.wasm"), &wasm_bytes).expect("write app.wasm");
    std::fs::write(web.join(".gitignore"), b"secret").expect("write .gitignore");
    std::fs::write(scratch.join("outside.txt"), b"nope").expect("write outside.txt");
    (web.to_string_lossy().into_owned(), wasm_bytes)
}

// -- 1. Concurrency, keep-alive, HEAD, Date, close, static, access logs -----

#[test]
fn concurrent_keep_alive_head_date_close_static_and_access_logs() {
    let scratch = Scratch::new("http-core");
    let (web_dir, wasm_bytes) = setup_web_dir(&scratch);
    let bin = compile_native("http_srv", TEST_SERVER_SRC, scratch.path());
    let mut srv = start_server(&bin, &[("WEB_DIR", &web_dir)], None);

    // 50 concurrent requests across threads.
    let addr = srv.addr.clone();
    let handles: Vec<_> = (0..50)
        .map(|_| {
            let a = addr.clone();
            std::thread::spawn(move || {
                let r = send_one(&a, "GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n", false);
                assert_eq!(r.status, 200);
                assert_eq!(r.body, b"ok");
                assert!(r.head.contains("Date: ") && r.head.contains(" GMT\r\n"));
            })
        })
        .collect();
    for h in handles {
        h.join().expect("concurrent client thread");
    }

    // Keep-alive reuse: GET /api/json, HEAD /healthz, GET /close -> EOF.
    let mut s = connect(&srv.addr);
    s.write_all(b"GET /api/json HTTP/1.1\r\nHost: x\r\n\r\n")
        .expect("write json req");
    let mut reader = BufReader::new(s);
    let r_json = read_response(&mut reader, false);
    assert_eq!(r_json.status, 200);
    assert!(r_json.head.contains("application/json; charset=utf-8"));
    assert_eq!(r_json.body, b"{\"status\":\"ok\"}");

    reader
        .get_mut()
        .write_all(b"HEAD /healthz HTTP/1.1\r\nHost: x\r\n\r\n")
        .expect("write head req");
    let r_head = read_response(&mut reader, true);
    assert_eq!(r_head.status, 200);
    assert!(r_head.head.contains("Content-Length: 2\r\n"));
    assert!(r_head.head.contains("Connection: keep-alive\r\n"));

    reader
        .get_mut()
        .write_all(b"GET /close HTTP/1.1\r\nHost: x\r\n\r\n")
        .expect("write close req");
    let r_close = read_response(&mut reader, false);
    assert_eq!(r_close.status, 200);
    assert_eq!(r_close.body, b"bye");
    assert!(r_close.head.contains("Connection: close\r\n"));
    let mut eof_buf = [0u8; 1];
    assert_eq!(reader.read(&mut eof_buf).expect("eof after close"), 0);

    // 404, 405 + Allow, and static files (/, /index.html, /pkg/app.wasm).
    let r_404 = send_one(&srv.addr, "GET /missing HTTP/1.1\r\nHost: x\r\n\r\n", false);
    assert_eq!(r_404.status, 404);

    let r_405 = send_one(
        &srv.addr,
        "POST /healthz HTTP/1.1\r\nHost: x\r\n\r\n",
        false,
    );
    assert_eq!(r_405.status, 405);
    assert!(r_405.head.contains("Allow: GET, HEAD\r\n"));

    let r_root = send_one(&srv.addr, "GET / HTTP/1.1\r\nHost: x\r\n\r\n", false);
    assert_eq!(r_root.status, 200);
    assert!(r_root.head.contains("text/html; charset=utf-8"));
    assert_eq!(r_root.body, b"<h1>typhoon</h1>");

    let r_wasm = send_one(
        &srv.addr,
        "GET /pkg/app.wasm HTTP/1.1\r\nHost: x\r\n\r\n",
        false,
    );
    assert_eq!(r_wasm.status, 200);
    assert!(r_wasm.head.contains("application/wasm"));
    assert_eq!(r_wasm.body, wasm_bytes);

    // Access logs appear on stderr within 1 s.
    let mut saw_wasm_log = false;
    let deadline = Instant::now() + Duration::from_secs(1);
    while Instant::now() < deadline {
        match srv.err_rx.recv_timeout(Duration::from_millis(100)) {
            Ok(line) if line.contains("GET /pkg/app.wasm 200 ") => {
                saw_wasm_log = true;
                break;
            }
            Ok(_) => {}
            Err(_) => break,
        }
    }
    assert!(saw_wasm_log, "expected stderr access log within 1 s");
    assert_eq!(srv.stop_and_wait().code(), Some(0));
}

// -- 2. Pipelining (20 requests) & EOF draining -----------------------------

#[test]
fn pipelining_twenty_requests_and_eof_draining() {
    let scratch = Scratch::new("http-pipeline");
    let bin = compile_native("http_srv", TEST_SERVER_SRC, scratch.path());
    let mut srv = start_server(&bin, &[], None);

    // 20 pipelined requests on one keep-alive socket (exceeds 16/tick cap).
    let mut s1 = connect(&srv.addr);
    let batch20: String = (0..20)
        .map(|_| "GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n")
        .collect();
    s1.write_all(batch20.as_bytes())
        .expect("write 20 pipelined");
    let mut r1 = BufReader::new(s1);
    for i in 0..20 {
        let resp = read_response(&mut r1, false);
        assert_eq!(resp.status, 200, "pipelined response {i}");
        assert_eq!(resp.body, b"ok");
    }
    drop(r1);

    // 10 pipelined requests followed immediately by client FIN.
    let mut s2 = connect(&srv.addr);
    let batch10: String = (0..10)
        .map(|_| "GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n")
        .collect();
    s2.write_all(batch10.as_bytes())
        .expect("write 10 pipelined");
    s2.shutdown(Shutdown::Write).expect("client FIN");
    let mut r2 = BufReader::new(s2);
    for i in 0..10 {
        let resp = read_response(&mut r2, false);
        assert_eq!(resp.status, 200, "EOF pipelined response {i}");
        assert_eq!(resp.body, b"ok");
    }
    let mut extra = [0u8; 1];
    assert_eq!(r2.read(&mut extra).expect("eof after 10 responses"), 0);
    assert_eq!(srv.stop_and_wait().code(), Some(0));
}

#[test]
fn expected_len_resets_after_slow_post() {
    let scratch = Scratch::new("http-expected-len-reset");
    let bin = compile_native("http_srv", TEST_SERVER_SRC, scratch.path());
    let mut srv = start_server(&bin, &[], None);

    // Chunked-arrival 16 KiB POST body (exercises expected_len cache + reset):
    // pause after first chunk so server caches expected_len, then send a follow-up
    // GET on the same connection to prove expected_len is cleared back to 0.
    let payload = vec![b'B'; 16_384];
    let mut s3 = connect(&srv.addr);
    let hdr = format!(
        "POST /echo HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n",
        payload.len()
    );
    s3.write_all(hdr.as_bytes()).expect("write echo headers");
    s3.write_all(&payload[..128]).expect("write first chunk");
    std::thread::sleep(Duration::from_millis(20));
    for chunk in payload[128..].chunks(128) {
        s3.write_all(chunk).expect("write body chunk");
    }
    let mut r3 = BufReader::new(s3);
    let echo_resp = read_response(&mut r3, false);
    assert_eq!(echo_resp.status, 200);
    assert_eq!(echo_resp.body, payload);
    r3.get_mut()
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n")
        .expect("write follow-up GET after slow POST");
    let follow_resp = read_response(&mut r3, false);
    assert_eq!(follow_resp.status, 200);
    assert_eq!(follow_resp.body, b"ok");
    drop(r3);

    // Slow-body POST followed immediately by a pipelined GET in the final write.
    let pipe_body = vec![b'C'; 8192];
    let mut s4 = connect(&srv.addr);
    let hdr4 = format!(
        "POST /echo HTTP/1.1\r\nHost: x\r\nContent-Length: {}\r\n\r\n",
        pipe_body.len()
    );
    s4.write_all(hdr4.as_bytes()).expect("write pipe POST head");
    s4.write_all(&pipe_body[..1024])
        .expect("write partial POST body");
    std::thread::sleep(Duration::from_millis(20));
    let mut tail = pipe_body[1024..].to_vec();
    tail.extend_from_slice(b"GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n");
    s4.write_all(&tail)
        .expect("write remaining body + pipelined GET");
    let mut r4 = BufReader::new(s4);
    let r4_post = read_response(&mut r4, false);
    assert_eq!(r4_post.status, 200);
    assert_eq!(r4_post.body, pipe_body);
    let r4_get = read_response(&mut r4, false);
    assert_eq!(r4_get.status, 200);
    assert_eq!(r4_get.body, b"ok");
    drop(r4);

    assert_eq!(srv.stop_and_wait().code(), Some(0));
}

// Pipelining flood (~4.8 MB = 140,000 minimal requests) must complete within 5 s;
// without skipping reads while `tok in st.pending`, `read_buf` grows without
// bound and quadratic slice copying exceeds the 5 s deadline.
#[test]
fn pipelining_flood_completes_within_deadline() {
    const FLOOD_REQS: usize = 140_000;
    let scratch = Scratch::new("http-flood");
    let bin = compile_native("http_srv", TEST_SERVER_SRC, scratch.path());
    let mut srv = start_server(&bin, &[("ACCESS_LOG", "0")], None);

    let flood_sock = connect(&srv.addr);
    let mut flood_writer = flood_sock.try_clone().expect("clone flood socket");
    let started = Instant::now();
    let deadline = started + HARD_TIMEOUT;
    let flood_thread = std::thread::spawn(move || {
        let req = b"GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n";
        let mut chunk = Vec::with_capacity(req.len() * 1000);
        for _ in 0..1000 {
            chunk.extend_from_slice(req);
        }
        for _ in 0..(FLOOD_REQS / 1000) {
            if flood_writer.write_all(&chunk).is_err() {
                break;
            }
        }
    });

    let mut r_flood = BufReader::with_capacity(64 * 1024, flood_sock);
    let mut line = Vec::with_capacity(128);
    let mut body = [0u8; 2];
    for i in 0..FLOOD_REQS {
        assert!(
            Instant::now() < deadline,
            "pipelining flood timed out after {i}/{FLOOD_REQS} responses ({:?})",
            started.elapsed()
        );
        line.clear();
        let n = r_flood.read_until(b'\n', &mut line).expect("read status");
        assert!(
            n > 0 && line.starts_with(b"HTTP/1.1 200 OK\r\n"),
            "resp {i}"
        );
        loop {
            line.clear();
            let h = r_flood.read_until(b'\n', &mut line).expect("read hdr");
            assert!(h > 0, "unexpected EOF in headers at resp {i}");
            if line == b"\r\n" {
                break;
            }
        }
        r_flood.read_exact(&mut body).expect("read ok body");
        assert_eq!(&body, b"ok", "bad body at resp {i}");
    }
    flood_thread.join().expect("flood writer thread");
    assert!(
        started.elapsed() < HARD_TIMEOUT,
        "{FLOOD_REQS} pipelining flood exceeded 5 s: {:?}",
        started.elapsed()
    );
    let after = send_one(&srv.addr, "GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n", false);
    assert_eq!(after.status, 200);
    assert_eq!(srv.stop_and_wait().code(), Some(0));
}

// -- 3. Protocol errors (400/431 without RST/413/501) & traversal -----------

#[test]
fn protocol_errors_431_without_rst_413_501_and_traversal() {
    let scratch = Scratch::new("http-errors");
    let (web_dir, _) = setup_web_dir(&scratch);
    let bin = compile_native("http_srv", TEST_SERVER_SRC, scratch.path());
    let mut srv = start_server(
        &bin,
        &[("WEB_DIR", &web_dir), ("MAX_BODY_BYTES", "1024")],
        None,
    );

    assert_eq!(send_one(&srv.addr, "BADLINE\r\n\r\n", false).status, 400);
    assert_eq!(
        send_one(
            &srv.addr,
            "POST /echo HTTP/1.1\r\nHost: x\r\nContent-Length: 2048\r\n\r\n",
            false
        )
        .status,
        413
    );
    assert_eq!(
        send_one(
            &srv.addr,
            "POST /echo HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n",
            false
        )
        .status,
        501
    );

    // Traversal rejections (.., %2e%2e, %2f, /.gitignore).
    for path in [
        "/../outside.txt",
        "/%2e%2e/outside.txt",
        "/pkg%2fapp.wasm",
        "/.gitignore",
    ] {
        let req = format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n");
        let resp = send_one(&srv.addr, &req, false);
        assert_eq!(resp.status, 400, "expected 400 for {path}");
    }

    // 431 intact without RST while client keeps writing oversized headers.
    let mut s = connect(&srv.addr);
    let mut big = String::from("GET / HTTP/1.1\r\nHost: x\r\nX-Big: ");
    big.push_str(&"a".repeat(32_768));
    big.push_str("\r\n\r\n");
    for chunk in big.as_bytes().chunks(4096) {
        match s.write_all(chunk) {
            Ok(()) => {}
            Err(e) if matches!(e.kind(), ErrorKind::BrokenPipe | ErrorKind::ConnectionReset) => {
                break;
            }
            Err(e) => panic!("unexpected write error on 431 client: {e}"),
        }
    }
    let mut reader = BufReader::new(s);
    let r431 = read_response(&mut reader, false);
    assert_eq!(r431.status, 431);
    assert!(r431.head.contains("Connection: close\r\n"));

    // Exactly 100 header fields passes; 101 header fields with Content-Length: 65536
    // and no body sent must return 431 immediately (not wait for body or 408).
    let mut req100 = String::from("GET /healthz HTTP/1.1\r\nHost: x\r\n");
    for i in 0..99 {
        req100.push_str(&format!("X-{i}: 1\r\n"));
    }
    req100.push_str("\r\n");
    let r100 = send_one(&srv.addr, &req100, false);
    assert_eq!(r100.status, 200);
    assert_eq!(r100.body, b"ok");

    let mut req101 = String::from("POST /echo HTTP/1.1\r\nHost: x\r\nContent-Length: 65536\r\n");
    for i in 0..99 {
        req101.push_str(&format!("X-{i}: 1\r\n"));
    }
    req101.push_str("\r\n");
    assert!(
        req101.len() < 8192,
        "test must trigger field cap, not byte cap"
    );
    let t0 = Instant::now();
    let r101 = send_one(&srv.addr, &req101, false);
    assert_eq!(r101.status, 431);
    assert!(r101.head.contains("Connection: close\r\n"));
    assert!(
        t0.elapsed() < Duration::from_secs(1),
        "expected immediate 431 without waiting for body, took {:?}",
        t0.elapsed()
    );

    assert_eq!(srv.stop_and_wait().code(), Some(0));
}

// -- 4. Slow clients, slowloris (408 header & body), idle close isolation ---

#[test]
fn slow_clients_slowloris_408_and_idle_timeout_isolation() {
    let scratch = Scratch::new("http-timeouts");
    let bin = compile_native("http_srv", TEST_SERVER_SRC, scratch.path());
    let mut srv = start_server(
        &bin,
        &[("REQUEST_TIMEOUT_MS", "200"), ("IDLE_TIMEOUT_MS", "300")],
        None,
    );

    let mut silent = connect(&srv.addr);

    // True slow-header trickler: keeps sending 1 byte every 60 ms (< 200 ms)
    // to prove 408 measures from the first byte of the request, not last byte.
    let mut slow_hdr = connect(&srv.addr);
    let hdr_start = Instant::now();
    slow_hdr
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: x\r\nX-Slow: ")
        .expect("initial slow header");
    spawn_trickler(
        slow_hdr.try_clone().expect("clone slow_hdr"),
        b'a',
        12,
        Duration::from_millis(60),
    );

    // True slow-body trickler: complete headers + 1 byte every 60 ms (< 200 ms).
    let mut slow_body = connect(&srv.addr);
    let body_start = Instant::now();
    slow_body
        .write_all(b"POST /echo HTTP/1.1\r\nHost: x\r\nContent-Length: 100\r\n\r\na")
        .expect("initial slow body");
    spawn_trickler(
        slow_body.try_clone().expect("clone slow_body"),
        b'b',
        12,
        Duration::from_millis(60),
    );

    // Fast client must remain unaffected while all three slow sockets are open.
    let fast = send_one(&srv.addr, "GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n", false);
    assert_eq!(fast.status, 200);
    assert_eq!(fast.body, b"ok");

    // Slow header and slow body both receive 408 well before trickling finishes.
    let mut r_hdr = BufReader::new(slow_hdr);
    assert_eq!(read_response(&mut r_hdr, false).status, 408);
    assert!(
        hdr_start.elapsed() < Duration::from_millis(700),
        "slow-header 408 took too long: {:?}",
        hdr_start.elapsed()
    );
    let mut r_body = BufReader::new(slow_body);
    assert_eq!(read_response(&mut r_body, false).status, 408);
    assert!(
        body_start.elapsed() < Duration::from_millis(700),
        "slow-body 408 took too long: {:?}",
        body_start.elapsed()
    );

    // Silent socket is closed on idle timeout.
    let mut b = [0u8; 1];
    assert_eq!(silent.read(&mut b).expect("silent socket EOF"), 0);
    assert_eq!(srv.stop_and_wait().code(), Some(0));
}

// -- 5. Multi-MB partial write & in-flight body mutation guard --------------

#[test]
fn large_writes_and_inflight_body_mutation_guard() {
    let scratch = Scratch::new("http-large-mut");
    let bin = compile_native("http_srv", TEST_SERVER_SRC, scratch.path());
    let mut srv = start_server(&bin, &[("ALLOC_LARGE", "1")], None);

    // Multi-MB two-phase partial write to a slow reader.
    let mut slow = connect(&srv.addr);
    let _ = slow.set_nodelay(true);
    set_rcvbuf(&slow, 131_072);
    slow.write_all(b"GET /large HTTP/1.1\r\nHost: x\r\n\r\n")
        .expect("request /large");
    std::thread::sleep(Duration::from_millis(40));
    let mut r_slow = BufReader::new(slow);
    let resp = read_response(&mut r_slow, false);
    assert_eq!(resp.status, 200);
    assert_eq!(resp.body.len(), LARGE_LEN);
    assert!(resp.body.iter().all(|&b| b == b'L'));
    drop(r_slow);

    // In-flight body mutation guard: stall /mut_large in STATE_WRITING, mutate
    // shared_buf via /shrink_shared, then verify affected socket closes cleanly
    // without panic or bytes past Content-Length while /healthz still works.
    let mut victim = connect(&srv.addr);
    let _ = victim.set_nodelay(true);
    set_rcvbuf(&victim, 32_768);
    victim
        .write_all(b"GET /mut_large HTTP/1.1\r\nHost: x\r\n\r\n")
        .expect("request /mut_large");
    std::thread::sleep(Duration::from_millis(60));

    let mut_resp = send_one(
        &srv.addr,
        "GET /shrink_shared HTTP/1.1\r\nHost: x\r\n\r\n",
        false,
    );
    assert_eq!(mut_resp.status, 200);
    assert_eq!(mut_resp.body, b"mutated");

    let mut raw = Vec::new();
    let _ = victim.read_to_end(&mut raw);
    let head_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|i| i + 4)
        .unwrap_or(0);
    let body_received = raw.len().saturating_sub(head_end);
    assert!(
        body_received < LARGE_LEN,
        "expected truncated stream after body mutation guard, got {body_received}"
    );

    let healthy = send_one(&srv.addr, "GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n", false);
    assert_eq!(healthy.status, 200);
    assert_eq!(healthy.body, b"ok");
    assert_eq!(srv.stop_and_wait().code(), Some(0));
}

// -- 6. EMFILE backoff pauses accept without spinning and recovers ----------

#[test]
fn emfile_backoff_pauses_accept_and_recovers() {
    let scratch = Scratch::new("http-emfile");
    let bin = compile_native("http_srv", TEST_SERVER_SRC, scratch.path());
    let mut srv = start_server(&bin, &[("ACCEPT_BACKOFF_MS", "100")], Some(28));

    let mut fillers = Vec::new();
    let mut pause_logs = 0usize;
    let deadline = Instant::now() + HARD_TIMEOUT;
    while pause_logs == 0 && Instant::now() < deadline {
        if fillers.len() < 40
            && let Ok(s) = TcpStream::connect(&srv.addr)
        {
            fillers.push(s);
        }
        while let Ok(line) = srv.err_rx.try_recv() {
            if line.contains("http accept paused:") {
                pause_logs += 1;
            }
        }
        if pause_logs == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(pause_logs >= 1, "expected http accept paused log on EMFILE");

    let window_start = Instant::now();
    std::thread::sleep(Duration::from_millis(320));
    while let Ok(line) = srv.err_rx.try_recv() {
        if line.contains("http accept paused:") {
            pause_logs += 1;
        }
    }
    let max_logs = window_start.elapsed().as_millis() as usize / 100 + 2;
    assert!(
        pause_logs <= max_logs,
        "expected <= {max_logs} pause logs, got {pause_logs}"
    );

    fillers.clear();
    let rec_deadline = Instant::now() + HARD_TIMEOUT;
    loop {
        if let Ok(mut s) = TcpStream::connect(&srv.addr) {
            s.set_read_timeout(Some(Duration::from_millis(500)))
                .expect("timeout");
            if s.write_all(b"GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n")
                .is_ok()
            {
                let mut r = BufReader::new(s);
                let resp = read_response(&mut r, false);
                assert_eq!(resp.status, 200);
                assert_eq!(resp.body, b"ok");
                break;
            }
        }
        assert!(
            Instant::now() < rec_deadline,
            "server did not recover after EMFILE"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(srv.stop_and_wait().code(), Some(0));
}

// -- 7. SIGTERM drains slow response & kernel-buffered unread request -------

#[test]
fn sigterm_drains_slow_response_and_kernel_buffered_request() {
    let scratch = Scratch::new("http-sigterm");
    let bin = compile_native("http_srv", TEST_SERVER_SRC, scratch.path());
    let mut srv = start_server(&bin, &[("ALLOC_LARGE", "1")], None);

    // (a) Slow-writing multi-MB response stalled in STATE_WRITING.
    let mut slow = connect(&srv.addr);
    let _ = slow.set_nodelay(true);
    set_rcvbuf(&slow, 131_072);
    slow.write_all(b"GET /large HTTP/1.1\r\nHost: x\r\n\r\n")
        .expect("write /large");

    // (b) Idle keep-alive connection ready for a kernel-buffered request.
    let mut ka = connect(&srv.addr);
    ka.write_all(b"GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n")
        .expect("warmup healthz");
    let mut ka_reader = BufReader::new(ka);
    let warm = read_response(&mut ka_reader, false);
    assert_eq!(warm.status, 200);
    assert!(warm.head.contains("Connection: keep-alive\r\n"));

    std::thread::sleep(Duration::from_millis(60));
    let pid = srv.pid();
    // Pause server briefly so the second keep-alive request sits unread in the
    // kernel buffer when SIGTERM arrives, deterministically exercising §4.4.2 #7.
    // SAFETY: `pid` is the live child process spawned by this test.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGSTOP) }, 0);
    std::thread::sleep(Duration::from_millis(30));
    ka_reader
        .get_mut()
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n")
        .expect("write kernel-buffered request");
    std::thread::sleep(Duration::from_millis(30));
    let t0 = Instant::now();
    // SAFETY: `pid` is the live child process spawned by this test.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    // SAFETY: `pid` is the live child process spawned by this test.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGCONT) }, 0);

    // (b) Kernel-buffered request must complete with Connection: close.
    let ka_after = read_response(&mut ka_reader, false);
    assert_eq!(ka_after.status, 200);
    assert_eq!(ka_after.body, b"ok");
    assert!(
        ka_after.head.contains("Connection: close\r\n"),
        "expected Connection: close during shutdown, got:\n{}",
        ka_after.head
    );

    // (a) Slow-writing multi-MB response must finish draining completely.
    let mut slow_reader = BufReader::new(slow);
    let large_resp = read_response(&mut slow_reader, false);
    assert_eq!(large_resp.status, 200);
    assert_eq!(large_resp.body.len(), LARGE_LEN);
    assert!(large_resp.body.iter().all(|&b| b == b'L'));

    let status = srv.child.wait_within(Duration::from_secs(2));
    assert_eq!(status.code(), Some(0));
    assert!(
        t0.elapsed() <= Duration::from_secs(2),
        "graceful shutdown exceeded 2 s: {:?}",
        t0.elapsed()
    );
}
