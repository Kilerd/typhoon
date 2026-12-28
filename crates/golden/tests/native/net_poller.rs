//! Event-loop tests of RFC-0013 `std.net.Poller` (PR B,
//! §4.11 #2): slow client + idle timeout, chunked partial reads & multi-MB
//! partial writes (`would_block` + `POLLOUT` + `write_from`), `EMFILE` backoff
//! under lowered `RLIMIT_NOFILE`, and `SIGTERM` waking blocked `wait(-1)` with
//! in-flight response draining and graceful exit in <= 2 s.

use std::io::{Read, Write};
use std::net::{Shutdown, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::compiler::Compiler;
use crate::proc::{KillOnDrop, set_rcvbuf, spawn_with_default_signals};
use crate::run::{Test, tests};
use crate::scratch::Scratch;
use crate::streams::{Lines, recv_line as recv_line_within, spawn_line_reader};

/// The tests of this file.
pub(super) fn tests() -> Vec<Test> {
    tests![
        slow_client_does_not_block_active_client_and_times_out,
        chunked_reads_and_multi_mb_partial_writes_roundtrip,
        emfile_backoff_pauses_accept_without_spinning_and_recovers,
        sigterm_wakes_blocked_wait_drains_inflight_and_exits_zero,
        sigterm_before_wait_wakes_via_self_pipe_without_lost_wakeup,
    ]
}

const HARD_TIMEOUT: Duration = Duration::from_secs(5);

fn recv_line(rx: &Lines, label: &str) -> String {
    recv_line_within(rx, HARD_TIMEOUT, label)
}

fn spawn_poller_child(bin: &Path, nofile_limit: Option<u64>) -> KillOnDrop {
    let mut cmd = Command::new(bin);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    spawn_with_default_signals(&mut cmd, nofile_limit)
}

// -- 1. Slow client isolation + idle timeout --------------------------------

const IDLE_TIMEOUT_SRC: &str = r#"
import std.io;
import std.net;
import std.time;

const IDLE_NS: int = 1_000_000_000;
const LIMIT_NS: int = 4_500_000_000;

struct Conn {
    stream: net.TcpStream
    last_ns: int
}

fn main() -> Result<None, io.IoError> {
    let ln = net.listen("127.0.0.1:0")?;
    let p = net.poller()?;
    p.register_listener(ln, 0)?;
    print(ln.local_addr()?);
    io.flush();

    let conns: dict<int, Conn> = {};
    let buf = bytes();
    let mut seq = 1;
    let mut served = 0;
    let mut timed_out = 0;
    let end_ns = time.monotonic_ns() + LIMIT_NS;

    while (served < 1 or timed_out < 1) and time.monotonic_ns() < end_ns {
        let mut wait_ms = 200;
        if len(conns) > 0 {
            let now = time.monotonic_ns();
            let mut dl = now + IDLE_NS;
            for t in conns {
                dl = min(dl, conns[t].last_ns + IDLE_NS);
            }
            wait_ms = max(0, (dl - now + 999_999) // 1_000_000);
        }
        for ev in p.wait(wait_ms)? {
            let now = time.monotonic_ns();
            let t = ev.token();
            if t == 0 {
                while True {
                    let s = ln.accept();
                    if s is Err {
                        if s.would_block() { break; }
                        return Err(s);
                    }
                    p.register(s, seq, True, False)?;
                    conns[seq] = Conn(stream=s, last_ns=now);
                    seq += 1;
                }
            } else if t in conns {
                let c = conns[t];
                buf.clear();
                let n = c.stream.read_into(buf, 64);
                if n is Err {
                    if not n.would_block() { conns.pop(t).stream.close(); }
                } else if n == 0 {
                    conns.pop(t).stream.close();
                } else {
                    c.last_ns = now;
                    let _ = c.stream.write("pong")?;
                    c.stream.shutdown_write()?;
                    conns.pop(t).stream.close();
                    served += 1;
                }
            }
        }
        let check_ns = time.monotonic_ns();
        for t in conns.keys() {
            if check_ns - conns[t].last_ns >= IDLE_NS {
                conns.pop(t).stream.close();
                timed_out += 1;
            }
        }
    }
    ln.close();
    p.close();
    print("done:", served, timed_out);
    return Ok(None);
}
"#;

fn slow_client_does_not_block_active_client_and_times_out(cc: &Compiler) {
    let scratch = Scratch::new("net-poller-idle");
    let bin = cc.build_source("idle_srv", IDLE_TIMEOUT_SRC, scratch.path());
    let mut child = spawn_poller_child(&bin, None);
    let out_rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));
    let addr = recv_line(&out_rx, "local_addr").trim().to_string();

    // Silent client connects first and sends nothing.
    let mut silent = TcpStream::connect(&addr).expect("connect silent client");
    silent
        .set_read_timeout(Some(HARD_TIMEOUT))
        .expect("set silent timeout");

    // Active client connects right after and must receive "pong" immediately
    // without waiting for the 1 s idle timeout.
    let active_t0 = Instant::now();
    let mut active = TcpStream::connect(&addr).expect("connect active client");
    active
        .set_read_timeout(Some(HARD_TIMEOUT))
        .expect("set active timeout");
    active.write_all(b"ping").expect("write ping");
    let mut reply = Vec::new();
    active.read_to_end(&mut reply).expect("read pong");
    assert_eq!(reply, b"pong");
    assert!(
        active_t0.elapsed() < Duration::from_millis(500),
        "slow client blocked active client: {:?}",
        active_t0.elapsed()
    );

    // Silent client must be closed by idle timeout (EOF).
    let mut buf = [0u8; 16];
    let n = silent.read(&mut buf).expect("read eof on silent client");
    assert_eq!(n, 0, "expected EOF after idle close");
    assert_eq!(recv_line(&out_rx, "done"), "done: 1 1\n");
    assert_eq!(child.wait_within(HARD_TIMEOUT).code(), Some(0));
    out_rx.assert_end(HARD_TIMEOUT);
}

// -- 2. Chunked partial reads & multi-MB partial writes ---------------------

const MULTI_MB_SRC: &str = r#"
import std.io;
import std.net;
import std.time;

const LIMIT_NS: int = 4_500_000_000;

fn main() -> Result<None, io.IoError> {
    let ln = net.listen("127.0.0.1:0")?;
    let p = net.poller()?;
    p.register_listener(ln, 0)?;
    print(ln.local_addr()?);
    io.flush();

    let end_ns = time.monotonic_ns() + LIMIT_NS;
    let mut client: net.TcpStream | None = None;
    while client is None and time.monotonic_ns() < end_ns {
        for ev in p.wait(200)? {
            if ev.token() == 0 {
                let s = ln.accept();
                if s is Ok {
                    client = s;
                } else if not s.would_block() {
                    return Err(s);
                }
            }
        }
    }
    ln.close();
    let s = client;
    if s is None { panic("timeout waiting for client"); }
    p.register(s, 1, True, False)?;

    let data = bytes();
    let mut read_chunks = 0;
    let mut read_done = False;
    while not read_done and time.monotonic_ns() < end_ns {
        for ev in p.wait(200)? {
            if ev.token() == 1 and ev.is_readable() {
                while True {
                    let n = s.read_into(data, 4096);
                    if n is Err {
                        if n.would_block() { break; }
                        return Err(n);
                    } else if n == 0 {
                        read_done = True;
                        break;
                    } else {
                        read_chunks += 1;
                    }
                }
            }
        }
    }
    if not read_done { panic("timeout reading payload"); }

    let total = len(data);
    let mut off = 0;
    let mut write_calls = 0;
    let mut wb_hits = 0;
    p.modify(1, False, True)?;
    while off < total and time.monotonic_ns() < end_ns {
        for ev in p.wait(200)? {
            if ev.token() == 1 and ev.is_writable() {
                while off < total {
                    let w = s.write_from(data, off);
                    if w is Err {
                        if w.would_block() {
                            wb_hits += 1;
                            break;
                        }
                        return Err(w);
                    } else {
                        write_calls += 1;
                        off += w;
                    }
                }
            }
        }
    }
    if off < total { panic("timeout writing payload"); }
    s.shutdown_write()?;
    s.close();
    p.close();
    print("summary:", total, read_chunks, write_calls, wb_hits);
    return Ok(None);
}
"#;

fn chunked_reads_and_multi_mb_partial_writes_roundtrip(cc: &Compiler) {
    let scratch = Scratch::new("net-poller-multimb");
    let bin = cc.build_source("multimb_srv", MULTI_MB_SRC, scratch.path());
    let mut child = spawn_poller_child(&bin, None);
    let out_rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));
    let addr = recv_line(&out_rx, "local_addr").trim().to_string();

    const PAYLOAD_LEN: usize = 4 * 1024 * 1024;
    let payload: Vec<u8> = (0..PAYLOAD_LEN)
        .map(|i| ((i.wrapping_mul(31).wrapping_add(17)) & 0xff) as u8)
        .collect();

    let mut conn = TcpStream::connect(&addr).expect("connect multi-mb client");
    conn.set_read_timeout(Some(HARD_TIMEOUT))
        .expect("set read timeout");
    conn.set_write_timeout(Some(HARD_TIMEOUT))
        .expect("set write timeout");
    // Cap receive buffer so the 4 MiB echo is guaranteed to fill kernel buffers
    // and exercise non-blocking partial writes (`write_from` + `would_block` + POLLOUT).
    set_rcvbuf(&conn, 32 * 1024);

    // Send 4 MiB + FIN so the server finishes chunked reading, then wait briefly
    // so the server fills kernel buffers and triggers partial writes / would_block.
    conn.write_all(&payload).expect("write 4 MiB payload");
    conn.shutdown(Shutdown::Write).expect("shutdown write");
    std::thread::sleep(Duration::from_millis(50));

    let mut received = Vec::with_capacity(PAYLOAD_LEN);
    conn.read_to_end(&mut received).expect("read echoed 4 MiB");
    assert_eq!(received.len(), PAYLOAD_LEN);
    assert_eq!(received, payload);

    let summary = recv_line(&out_rx, "summary");
    let parts: Vec<&str> = summary.split_whitespace().collect();
    assert_eq!(parts[0], "summary:");
    let total: usize = parts[1].parse().expect("total");
    let read_chunks: usize = parts[2].parse().expect("read_chunks");
    let write_calls: usize = parts[3].parse().expect("write_calls");
    let wb_hits: usize = parts[4].parse().expect("wb_hits");
    assert_eq!(total, PAYLOAD_LEN);
    assert!(read_chunks >= 512, "expected chunked reads: {summary}");
    assert!(write_calls >= 2, "expected partial writes: {summary}");
    assert!(
        wb_hits >= 1,
        "expected would_block + POLLOUT resume: {summary}"
    );
    assert_eq!(child.wait_within(HARD_TIMEOUT).code(), Some(0));
    out_rx.assert_end(HARD_TIMEOUT);
}

// -- 3. EMFILE backoff under lowered RLIMIT_NOFILE --------------------------

const EMFILE_BACKOFF_SRC: &str = r#"
import std.io;
import std.net;
import std.time;

const BACKOFF_NS: int = 150_000_000;
const LIMIT_NS: int = 4_500_000_000;

fn main() -> Result<None, io.IoError> {
    let ln = net.listen("127.0.0.1:0")?;
    let p = net.poller()?;
    p.register_listener(ln, 0)?;
    print(ln.local_addr()?);
    io.flush();

    let conns: dict<int, net.TcpStream> = {};
    let buf = bytes();
    let mut seq = 1;
    let mut paused = False;
    let mut resume_ns = 0;
    let mut pause_waits = 0;
    let mut recovered = False;
    let end_ns = time.monotonic_ns() + LIMIT_NS;

    while not recovered and time.monotonic_ns() < end_ns {
        let mut wait_ms = 200;
        if paused {
            wait_ms = max(0, (resume_ns - time.monotonic_ns() + 999_999) // 1_000_000);
            pause_waits += 1;
        }
        for ev in p.wait(wait_ms)? {
            let t = ev.token();
            if t == 0 and not paused {
                while True {
                    let s = ln.accept();
                    if s is Err {
                        if not s.would_block() {
                            eprint("accept paused:", s.message());
                            p.unregister(0);
                            paused = True;
                            resume_ns = time.monotonic_ns() + BACKOFF_NS;
                        }
                        break;
                    }
                    p.register(s, seq, True, False)?;
                    conns[seq] = s;
                    seq += 1;
                }
            } else if t in conns {
                let s = conns[t];
                buf.clear();
                let n = s.read_into(buf, 64);
                if n is Err {
                    if not n.would_block() { conns.pop(t).close(); }
                } else if n == 0 {
                    conns.pop(t).close();
                } else {
                    let _ = s.write("recovered")?;
                    s.shutdown_write()?;
                    conns.pop(t).close();
                    recovered = True;
                }
            }
        }
        if paused and time.monotonic_ns() >= resume_ns {
            p.register_listener(ln, 0)?;
            paused = False;
        }
    }
    for t in conns.keys() { conns.pop(t).close(); }
    ln.close();
    p.close();
    print("recovered:", recovered, pause_waits);
    return Ok(None);
}
"#;

fn emfile_backoff_pauses_accept_without_spinning_and_recovers(cc: &Compiler) {
    let scratch = Scratch::new("net-poller-emfile");
    let bin = cc.build_source("emfile_srv", EMFILE_BACKOFF_SRC, scratch.path());
    let mut child = spawn_poller_child(&bin, Some(28));
    let out_rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));
    let err_rx = spawn_line_reader(child.child.stderr.take().expect("piped stderr"));
    let addr = recv_line(&out_rx, "local_addr").trim().to_string();

    // Open filler connections until the server hits EMFILE and pauses accept.
    let mut fillers = Vec::new();
    let mut pause_logs = 0usize;
    let deadline = Instant::now() + HARD_TIMEOUT;
    while pause_logs == 0 && Instant::now() < deadline {
        if fillers.len() < 40
            && let Ok(s) = TcpStream::connect(&addr)
        {
            fillers.push(s);
        }
        while let Some(line) = err_rx.try_next() {
            if line.contains("accept paused:") {
                pause_logs += 1;
            }
        }
        if pause_logs == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    assert!(pause_logs >= 1, "expected EMFILE accept pause log");
    let window_start = Instant::now();

    // Hold fillers across ~2 backoff windows (320 ms) and confirm <= 1 pause log per 100 ms.
    std::thread::sleep(Duration::from_millis(320));
    while let Some(line) = err_rx.try_next() {
        if line.contains("accept paused:") {
            pause_logs += 1;
        }
    }
    let elapsed_ms = window_start.elapsed().as_millis() as usize;
    let max_logs = elapsed_ms / 100 + 1;
    assert!(
        pause_logs <= max_logs,
        "expected <= {max_logs} pause logs over {elapsed_ms} ms, got {pause_logs}"
    );

    // Close all fillers so descriptors free up, then verify the server recovers.
    fillers.clear();
    let mut client = TcpStream::connect(&addr).expect("connect recovery client");
    client
        .set_read_timeout(Some(HARD_TIMEOUT))
        .expect("set recovery timeout");
    client.write_all(b"go").expect("write recovery request");
    let mut reply = Vec::new();
    client.read_to_end(&mut reply).expect("read recovery reply");
    assert_eq!(reply, b"recovered");

    let done = recv_line(&out_rx, "recovered");
    let parts: Vec<&str> = done.split_whitespace().collect();
    assert_eq!(parts[0], "recovered:");
    assert_eq!(parts[1], "True");
    let pause_waits: usize = parts[2].parse().expect("pause_waits");
    assert!(
        pause_waits <= 40,
        "server spun during EMFILE backoff: pause_waits={pause_waits}"
    );
    assert_eq!(child.wait_within(HARD_TIMEOUT).code(), Some(0));
    out_rx.assert_end(HARD_TIMEOUT);
}

// -- 4. SIGTERM wakes blocked wait(-1), drains in-flight, exits 0 <= 2 s ----

const SIGTERM_DRAIN_SRC: &str = r#"
import std.io;
import std.net;
import std.signal;
import std.time;

const GRACE_NS: int = 1_500_000_000;
const LIMIT_NS: int = 4_500_000_000;

fn main() -> Result<None, io.IoError> {
    signal.catch_shutdown();
    let ln = net.listen("127.0.0.1:0")?;
    let p = net.poller()?;
    p.register_listener(ln, 0)?;
    print(ln.local_addr()?);
    io.flush();

    let end_ns = time.monotonic_ns() + LIMIT_NS;
    let mut client: net.TcpStream | None = None;
    while client is None and time.monotonic_ns() < end_ns {
        for ev in p.wait(200)? {
            if ev.token() == 0 {
                let s = ln.accept();
                if s is Ok {
                    client = s;
                } else if not s.would_block() {
                    return Err(s);
                }
            }
        }
    }
    let s = client;
    if s is None { panic("timeout waiting for client"); }
    p.register(s, 1, True, False)?;

    let req = bytes();
    while len(req) < 4 and time.monotonic_ns() < end_ns {
        for ev in p.wait(200)? {
            if ev.token() == 1 and ev.is_readable() {
                let n = s.read_into(req, 4 - len(req));
                if n is Err {
                    if not n.would_block() { return Err(n); }
                }
            }
        }
    }
    print("blocking");
    io.flush();

    # Block indefinitely in wait(-1) until SIGTERM arrives via self-pipe.
    while not signal.shutdown_requested() {
        let _ = p.wait(-1)?;
    }

    # Shutdown requested: stop accepting and drain a 128 KiB in-flight response.
    ln.close();
    let resp = bytes();
    let mut k = 0;
    while k < 16384 {
        resp.extend("abcdefgh");
        k += 1;
    }
    let mut off = 0;
    let mut drain_waits = 0;
    let deadline = time.monotonic_ns() + GRACE_NS;
    p.modify(1, False, True)?;
    while off < len(resp) and time.monotonic_ns() < deadline {
        let wait_ms = max(0, (deadline - time.monotonic_ns() + 999_999) // 1_000_000);
        drain_waits += 1;
        for ev in p.wait(wait_ms)? {
            if ev.token() == 1 and ev.is_writable() {
                while off < len(resp) {
                    let w = s.write_from(resp, off);
                    if w is Err {
                        if w.would_block() { break; }
                        return Err(w);
                    } else {
                        off += w;
                    }
                }
            }
        }
    }
    s.shutdown_write()?;
    s.close();
    p.close();
    print("drained:", off, drain_waits);
    return Ok(None);
}
"#;

fn sigterm_wakes_blocked_wait_drains_inflight_and_exits_zero(cc: &Compiler) {
    let scratch = Scratch::new("net-poller-sigterm");
    let bin = cc.build_source("sigterm_srv", SIGTERM_DRAIN_SRC, scratch.path());
    let mut child = spawn_poller_child(&bin, None);
    let pid = child.child.id() as libc::pid_t;
    let out_rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));
    let addr = recv_line(&out_rx, "local_addr").trim().to_string();

    let mut client = TcpStream::connect(&addr).expect("connect sigterm client");
    client
        .set_read_timeout(Some(HARD_TIMEOUT))
        .expect("set read timeout");
    client.write_all(b"hold").expect("write hold");
    assert_eq!(recv_line(&out_rx, "blocking"), "blocking\n");

    // Wait briefly so the child is genuinely blocked in `p.wait(-1)`, then send SIGTERM.
    std::thread::sleep(Duration::from_millis(50));
    let t0 = Instant::now();
    // SAFETY: `pid` is the live child process we spawned.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);

    // Pause briefly before reading so a non-drained self-pipe would spin in `wait`.
    std::thread::sleep(Duration::from_millis(80));
    let mut body = Vec::new();
    client
        .read_to_end(&mut body)
        .expect("read drained response");
    assert_eq!(body.len(), 131_072);
    let (chunks, rem) = body.as_chunks::<8>();
    assert!(rem.is_empty() && chunks.iter().all(|c| c == b"abcdefgh"));

    let drained = recv_line(&out_rx, "drained");
    let parts: Vec<&str> = drained.split_whitespace().collect();
    assert_eq!(parts[0], "drained:");
    assert_eq!(parts[1], "131072");
    let drain_waits: usize = parts[2].parse().expect("drain_waits");
    assert!(
        drain_waits <= 100,
        "signal self-pipe was not drained (spun in wait): drain_waits={drain_waits}"
    );

    let status = child.wait_within(Duration::from_secs(2));
    assert_eq!(status.code(), Some(0));
    out_rx.assert_end(HARD_TIMEOUT);
    assert!(
        t0.elapsed() <= Duration::from_secs(2),
        "graceful shutdown took too long: {:?}",
        t0.elapsed()
    );
}

// -- 5. SIGTERM delivered before wait(-1) wakes via self-pipe (no lost wake)

const SIGTERM_PRE_WAIT_SRC: &str = r#"
import std.io;
import std.net;
import std.signal;

fn main() -> Result<None, io.IoError> {
    signal.catch_shutdown();
    let p = net.poller()?;
    print("armed");
    io.flush();
    # Wait until parent sends SIGTERM and closes/writes stdin, so SIGTERM is
    # guaranteed delivered BEFORE `p.wait(-1)` enters poll(2).
    let _ = io.read_line()?;
    let evs = p.wait(-1)?;
    print("woke:", len(evs), signal.shutdown_requested());
    p.close();
    return Ok(None);
}
"#;

fn sigterm_before_wait_wakes_via_self_pipe_without_lost_wakeup(cc: &Compiler) {
    let scratch = Scratch::new("net-poller-pre-sigterm");
    let bin = cc.build_source("pre_sigterm_srv", SIGTERM_PRE_WAIT_SRC, scratch.path());
    let mut cmd = Command::new(&bin);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_with_default_signals(&mut cmd, None);
    let pid = child.child.id() as libc::pid_t;
    let mut stdin = child.child.stdin.take().expect("piped stdin");
    let out_rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));
    assert_eq!(recv_line(&out_rx, "armed"), "armed\n");

    // Deliver SIGTERM before unblocking the child to call `p.wait(-1)`.
    // SAFETY: `pid` is the live child process we spawned.
    assert_eq!(unsafe { libc::kill(pid, libc::SIGTERM) }, 0);
    std::thread::sleep(Duration::from_millis(50));
    writeln!(stdin, "go").expect("release child into wait(-1)");
    stdin.flush().expect("flush stdin");

    assert_eq!(recv_line(&out_rx, "woke"), "woke: 0 True\n");
    assert_eq!(child.wait_within(Duration::from_secs(2)).code(), Some(0));
    out_rx.assert_end(HARD_TIMEOUT);
}
