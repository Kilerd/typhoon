//! Isolated pipelining-flood scaling test for `std.http`.
//!
//! Runs in its own test binary so that the tests of `native_integration` do not
//! contend for CPU while it measures baseline (`N`) vs `4 * N` scaling. It takes
//! the compiler from the environment as that test does.

// Shared with `native_integration`, which uses all of it.
#[allow(dead_code)]
#[path = "support/build.rs"]
mod build;
#[path = "support/compiler.rs"]
mod compiler;
#[allow(dead_code)]
#[path = "support/proc.rs"]
mod proc;
#[path = "support/run.rs"]
mod run;
#[path = "support/runtime_lib.rs"]
mod runtime_lib;
#[path = "../../../tests/support/scratch.rs"]
mod scratch;
#[allow(dead_code)]
#[path = "support/streams.rs"]
mod streams;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};

use compiler::Compiler;
use proc::{send_signal, spawn_with_default_signals};
use run::{Suite, tests};
use scratch::Scratch;
use streams::{recv_line, spawn_line_reader};

const START_TIMEOUT: Duration = Duration::from_secs(5);
const HANG_TIMEOUT: Duration = Duration::from_secs(60);
const WARMUP_REQS: usize = 1_000;
const BASE_REQS: usize = 60_000;
const RATIO_MARGIN: Duration = Duration::from_millis(250);

const FLOOD_SERVER_SRC: &str = r#"
import std.http;
import std.http.proto.Request;
import std.http.proto.Response;
import std.io;
import std.net;

struct HealthApp {}

impl http.Handler for HealthApp {
    fn handle(self, req: Request) -> Response {
        return Response.text(200, "ok");
    }
}

fn main() -> Result<None, io.IoError> {
    let cfg = http.ServerConfig(access_log=False);
    let ln = net.listen("127.0.0.1:0")?;
    print(ln.local_addr()?);
    io.flush();
    return http.serve_listener(ln, HealthApp(), cfg);
}
"#;

fn run_flood_batch(addr: &str, count: usize, deadline: Instant) -> Duration {
    let sock = TcpStream::connect(addr).expect("connect flood socket");
    sock.set_nodelay(true).expect("set nodelay");
    sock.set_read_timeout(Some(HANG_TIMEOUT))
        .expect("set read timeout");
    sock.set_write_timeout(Some(HANG_TIMEOUT))
        .expect("set write timeout");
    let mut writer = sock.try_clone().expect("clone flood socket");

    let started = Instant::now();
    let writer_thread = std::thread::spawn(move || {
        let req = b"GET /healthz HTTP/1.1\r\nHost: x\r\n\r\n";
        let mut chunk = Vec::with_capacity(req.len() * 1000);
        for _ in 0..1000 {
            chunk.extend_from_slice(req);
        }
        for _ in 0..(count / 1000) {
            if writer.write_all(&chunk).is_err() {
                break;
            }
        }
    });

    let mut reader = BufReader::with_capacity(64 * 1024, sock);
    let mut line = Vec::with_capacity(128);
    let mut body = [0u8; 2];
    for i in 0..count {
        assert!(
            Instant::now() < deadline,
            "pipelining flood hung after {i}/{count} responses"
        );
        line.clear();
        let n = reader.read_until(b'\n', &mut line).expect("read status");
        assert!(
            n > 0 && line.starts_with(b"HTTP/1.1 200 OK\r\n"),
            "resp {i}"
        );
        loop {
            line.clear();
            let h = reader.read_until(b'\n', &mut line).expect("read hdr");
            assert!(h > 0, "unexpected EOF in headers at resp {i}");
            if line == b"\r\n" {
                break;
            }
        }
        reader.read_exact(&mut body).expect("read ok body");
        assert_eq!(&body, b"ok", "bad body at resp {i}");
    }
    writer_thread.join().expect("flood writer thread");
    started.elapsed()
}

// Verifies pipelining flood scales linearly (`4 * N` takes ~4x `N`, well below
// `8 * T1 + margin`), rather than quadratically (~16x `T1`) when reads are not
// paused while `tok in st.pending`.
fn pipelining_flood_scales_linearly(cc: &Compiler) {
    let scratch = Scratch::new("http-flood");
    let bin = cc.build_source("http_flood_srv", FLOOD_SERVER_SRC, scratch.path());
    let mut cmd = Command::new(&bin);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = spawn_with_default_signals(&mut cmd, None);
    let out_rx = spawn_line_reader(child.stdout.take().expect("piped stdout"));
    let addr = recv_line(&out_rx, START_TIMEOUT, "local_addr")
        .trim()
        .to_string();

    let deadline = Instant::now() + HANG_TIMEOUT;
    let _ = run_flood_batch(&addr, WARMUP_REQS, deadline);
    let t1 = run_flood_batch(&addr, BASE_REQS, deadline);
    let t4 = run_flood_batch(&addr, BASE_REQS * 4, deadline);
    let ratio = t4.as_secs_f64() / t1.as_secs_f64().max(1e-9);
    let limit = t1 * 8 + RATIO_MARGIN;
    eprintln!(
        "pipelining flood ({BASE_REQS} vs {}): t1={t1:?}, t4={t4:?}, ratio={ratio:.2}x (limit={limit:?})",
        BASE_REQS * 4
    );
    assert!(
        t4 < limit,
        "pipelining flood scaled super-linearly: t1={t1:?} ({BASE_REQS} reqs), t4={t4:?} ({} reqs), ratio={ratio:.2}x >= limit {limit:?}",
        BASE_REQS * 4
    );

    send_signal(&child, libc::SIGTERM);
    assert_eq!(child.wait_within(Duration::from_secs(2)).code(), Some(0));
    out_rx.assert_end(START_TIMEOUT);
}

fn suites() -> Vec<Suite> {
    vec![("std_http_flood", tests![pipelining_flood_scales_linearly])]
}

fn main() -> ExitCode {
    run::run(Vec::new(), suites)
}
