//! End-to-end driver tests for RFC-0013 `std.net` TCP listener/stream
//! (PR A, §4.11 #2): `connect` errors (invalid address, connection refused,
//! timed out), queued peer-RST absorption on `accept`, loopback subprocess
//! round trip, `shutdown_write()` half-close with unread peer bytes,
//! `SO_LINGER` RST without `SIGPIPE`, IPv6 `[::1]:0`, `check_binary_deps`,
//! wasm CLI diagnostics, and opaque comparison diagnostics.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use typhoon_driver::{
    BuildOptions, Target, check_path, compile_path, compile_path_to_wasm, compile_source,
};

#[cfg(unix)]
use common::proc::KillOnDrop;
use common::proc::compile_native;
use common::{Scratch, ensure_runtime_lib};

const HARD_TIMEOUT: Duration = Duration::from_secs(5);

#[cfg(unix)]
fn spawn_line_reader<R: Read + Send + 'static>(stream: R) -> mpsc::Receiver<String> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        loop {
            let mut line = String::new();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    if tx.send(line).is_err() {
                        break;
                    }
                }
            }
        }
    });
    rx
}

#[cfg(unix)]
fn recv_line(rx: &mpsc::Receiver<String>, label: &str) -> String {
    rx.recv_timeout(HARD_TIMEOUT)
        .unwrap_or_else(|e| panic!("timed out waiting for `{label}`: {e}"))
}

/// Spawns `bin` with `SIGINT` and `SIGTERM` reset to `SIG_DFL` so background
/// runner environments that ignore signals do not affect child behavior.
#[cfg(unix)]
fn spawn_net_child(bin: &Path, args: &[&str], stdin: Stdio) -> KillOnDrop {
    use std::os::unix::process::CommandExt;

    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: `pre_exec` invokes only async-signal-safe `libc::signal`.
    unsafe {
        cmd.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::signal(libc::SIGTERM, libc::SIG_DFL);
            Ok(())
        });
    }
    KillOnDrop::new(cmd.spawn().expect("spawn net test binary"))
}

#[cfg(unix)]
fn run_child_stdout(bin: &Path, args: &[&str]) -> (i32, String, String) {
    let mut child = spawn_net_child(bin, args, Stdio::null());
    let out_rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));
    let err_rx = spawn_line_reader(child.child.stderr.take().expect("piped stderr"));
    let status = child.wait_within(HARD_TIMEOUT);
    let stdout: String = out_rx.into_iter().collect();
    let stderr: String = err_rx.into_iter().collect();
    (status.code().unwrap_or(-1), stdout, stderr)
}

#[cfg(unix)]
fn set_linger_zero(stream: &TcpStream) {
    let linger = libc::linger {
        l_onoff: 1,
        l_linger: 0,
    };
    // SAFETY: `stream` is an open TCP socket and `linger` is a valid `libc::linger`.
    let rc = unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_LINGER,
            (&raw const linger).cast(),
            size_of::<libc::linger>() as libc::socklen_t,
        )
    };
    assert_eq!(rc, 0, "setsockopt SO_LINGER failed");
}

#[cfg(unix)]
fn make_sockaddr_v4(addr: SocketAddr) -> Option<libc::sockaddr_in> {
    let SocketAddr::V4(v4) = addr else {
        return None;
    };
    // SAFETY: An all-zero byte pattern is a valid representation of `libc::sockaddr_in`.
    let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    #[cfg(target_os = "macos")]
    {
        sa.sin_len = size_of::<libc::sockaddr_in>() as u8;
    }
    sa.sin_family = libc::AF_INET as libc::sa_family_t;
    sa.sin_port = v4.port().to_be();
    sa.sin_addr = libc::in_addr {
        s_addr: u32::from_ne_bytes(v4.ip().octets()),
    };
    Some(sa)
}

#[cfg(unix)]
fn bind_backlog_one_listener() -> Option<(SocketAddr, libc::sockaddr_in, OwnedFd)> {
    let ln = TcpListener::bind("127.0.0.1:0").ok()?;
    let addr = ln.local_addr().ok()?;
    drop(ln);
    let sa = make_sockaddr_v4(addr)?;

    // SAFETY: `socket(2)` takes integer constants.
    let raw = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
    if raw < 0 {
        return None;
    }
    // SAFETY: `raw >= 0` is a newly created open socket owned exclusively here.
    let listen_fd = unsafe { OwnedFd::from_raw_fd(raw) };
    let one: libc::c_int = 1;
    // SAFETY: `one` is a valid `c_int`.
    let _ = unsafe {
        libc::setsockopt(
            listen_fd.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            (&raw const one).cast(),
            size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    let len = size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: `sa` is a valid `sockaddr_in` and `listen_fd` is open.
    if unsafe { libc::bind(listen_fd.as_raw_fd(), (&raw const sa).cast(), len) } != 0 {
        return None;
    }
    // SAFETY: `listen_fd` is a bound TCP socket.
    if unsafe { libc::listen(listen_fd.as_raw_fd(), 1) } != 0 {
        return None;
    }
    Some((addr, sa, listen_fd))
}

#[cfg(unix)]
fn poll_writable(fd: libc::c_int, timeout_ms: libc::c_int) -> libc::c_int {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLOUT,
        revents: 0,
    };
    // SAFETY: `pfd` is one valid `pollfd`.
    unsafe { libc::poll(&mut pfd, 1, timeout_ms) }
}

/// Opens a loopback listener with backlog 1 (never accepting) and saturates its
/// accept queue until two consecutive non-blocking fillers remain stalled in
/// `EINPROGRESS` for 250 ms, ensuring a subsequent `connect` deterministically
/// hits `timed out` on Linux and macOS without external network access.
#[cfg(unix)]
fn open_stalled_loopback_listener() -> Option<(SocketAddr, OwnedFd, Vec<OwnedFd>, usize)> {
    let (addr, sa, listen_fd) = bind_backlog_one_listener()?;
    let len = size_of::<libc::sockaddr_in>() as libc::socklen_t;
    let mut fillers = Vec::new();
    let mut consecutive_stalled = 0usize;

    for _ in 0..32 {
        // SAFETY: `socket(2)` takes integer constants.
        let raw = unsafe { libc::socket(libc::AF_INET, libc::SOCK_STREAM, 0) };
        if raw < 0 {
            break;
        }
        // SAFETY: `raw >= 0` is a newly created open socket owned exclusively here.
        let filler = unsafe { OwnedFd::from_raw_fd(raw) };
        let fd = filler.as_raw_fd();
        // SAFETY: `fd` is an open socket.
        let fl = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        // SAFETY: `fd` is open and `fl` came from `F_GETFL`.
        let _ = unsafe { libc::fcntl(fd, libc::F_SETFL, fl | libc::O_NONBLOCK) };
        // SAFETY: `sa` is a valid `sockaddr_in`.
        let rc = unsafe { libc::connect(fd, (&raw const sa).cast(), len) };
        let stalled = rc < 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::EINPROGRESS)
            && poll_writable(fd, 250) == 0;
        fillers.push(filler);
        if stalled {
            consecutive_stalled += 1;
            if consecutive_stalled >= 2 {
                let last_idx = fillers.len() - 1;
                return Some((addr, listen_fd, fillers, last_idx));
            }
        } else {
            consecutive_stalled = 0;
        }
    }
    None
}

// -- connect errors: invalid address, connection refused, timed out ---------

#[cfg(unix)]
#[test]
fn connect_errors_invalid_refused_and_timed_out() {
    let scratch = Scratch::new("net-connect-errors");
    let src = r#"
import std.env
import std.net

fn main() {
    let args = env.args()
    let addr = args[0]
    let timeout_ms = int.parse(args[1]).unwrap()
    let r = net.connect(addr, timeout_ms)
    if r is Ok {
        r.close()
        print("OK")
    } else {
        print(r.would_block())
        print(r.message())
    }
}
"#;
    let bin = compile_native("connect_err", src, scratch.path());

    for bad in ["localhost:80", "127.0.0.1", "127.0.0.1:70000"] {
        let (code, stdout, stderr) = run_child_stdout(&bin, &[bad, "500"]);
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, format!("False\nconnect {bad}: invalid address\n"));
    }

    let closed_addr = {
        let tmp = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
        tmp.local_addr().expect("local addr").to_string()
    };
    let (code, stdout, stderr) = run_child_stdout(&bin, &[&closed_addr, "2000"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(
        stdout,
        format!("False\nconnect {closed_addr}: connection refused\n")
    );

    let (stalled_addr, _ln, fillers, last_idx) = open_stalled_loopback_listener()
        .expect("must saturate loopback listen queue to test connect timeout");
    assert_eq!(
        poll_writable(fillers[last_idx].as_raw_fd(), 0),
        0,
        "stalled filler must still be incomplete before spawning child"
    );
    let addr_s = stalled_addr.to_string();
    let (code, stdout, stderr) = run_child_stdout(&bin, &[&addr_s, "120"]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, format!("False\nconnect {addr_s}: timed out\n"));
}

// -- H1: queued peer RST before accept is absorbed (Linux & macOS) ----------

const ACCEPT_QUEUED_RST_SRC: &str = r#"
import std.io
import std.net
import std.time

fn main() -> Result<None, io.IoError> {
    let ln = net.listen("127.0.0.1:0")?
    print(ln.local_addr()?)
    io.flush()

    let _ = io.read_line()?
    let first = ln.accept()
    if first is Err {
        print("err:", first.would_block())
    } else {
        first.close()
        let next = ln.accept()
        if next is Err {
            print("ok-then-err:", next.would_block())
        } else {
            next.close()
            print("ok-then-ok")
        }
    }
    io.flush()

    let _ = io.read_line()?
    let deadline = time.monotonic_ns() + 3_000_000_000
    let mut srv: net.TcpStream | None = None
    while srv is None and time.monotonic_ns() < deadline {
        let a = ln.accept()
        if a is Ok {
            srv = a
        } else if not a.would_block() {
            return Err(a)
        }
    }
    ln.close()
    let s = srv
    if s is None {
        panic("timeout waiting for second client")
    }
    let _ = s.write("ok")?
    s.shutdown_write()?
    s.close()
    print("done")
    return Ok(None)
}
"#;

#[cfg(unix)]
#[test]
fn accept_absorbs_queued_peer_rst_and_accepts_next_client() {
    let scratch = Scratch::new("net-accept-rst");
    let bin = compile_native("accept_rst", ACCEPT_QUEUED_RST_SRC, scratch.path());
    let mut child = spawn_net_child(&bin, &[], Stdio::piped());
    let mut stdin = child.child.stdin.take().expect("piped stdin");
    let out_rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));
    let addr = recv_line(&out_rx, "local_addr").trim().to_string();

    // Connect and immediately RST while queued in the accept backlog.
    // Wait >=200 ms so Darwin's async loopback dlil thread delivers the RST
    // before the server calls accept(2).
    let doomed = TcpStream::connect(&addr).expect("connect doomed client");
    set_linger_zero(&doomed);
    drop(doomed);
    std::thread::sleep(Duration::from_millis(200));

    writeln!(stdin, "go1").expect("signal first accept");
    stdin.flush().expect("flush stdin");
    let first_status = recv_line(&out_rx, "first accept status");
    #[cfg(target_os = "macos")]
    assert_eq!(first_status, "err: True\n");
    #[cfg(not(target_os = "macos"))]
    assert!(
        first_status == "err: True\n" || first_status == "ok-then-err: True\n",
        "unexpected first accept status: {first_status:?}"
    );

    // Subsequent healthy client must still be accepted normally.
    let mut healthy = TcpStream::connect(&addr).expect("connect healthy client");
    healthy
        .set_read_timeout(Some(HARD_TIMEOUT))
        .expect("set read timeout");
    writeln!(stdin, "go2").expect("signal second accept");
    stdin.flush().expect("flush stdin");

    let mut reply = Vec::new();
    healthy.read_to_end(&mut reply).expect("read reply");
    assert_eq!(reply, b"ok");
    assert_eq!(recv_line(&out_rx, "done"), "done\n");
    assert_eq!(child.wait_within(HARD_TIMEOUT).code(), Some(0));
}

// -- M2: shutdown_write() half-close with unread peer bytes (no RST) --------

const HALF_CLOSE_UNREAD_SRC: &str = r#"
import std.io
import std.net
import std.time

fn main() -> Result<None, io.IoError> {
    let ln = net.listen("127.0.0.1:0")?
    print(ln.local_addr()?)
    io.flush()

    let deadline = time.monotonic_ns() + 4_000_000_000
    let mut srv: net.TcpStream | None = None
    while srv is None and time.monotonic_ns() < deadline {
        let a = ln.accept()
        if a is Ok {
            srv = a
        } else if not a.would_block() {
            return Err(a)
        }
    }
    ln.close()
    let s = srv
    if s is None {
        panic("accept timeout")
    }

    let buf = bytes()
    while len(buf) < 4 and time.monotonic_ns() < deadline {
        let n = s.read_into(buf, 4 - len(buf))
        if n is Err {
            if not n.would_block() {
                return Err(n)
            }
        } else if n == 0 {
            panic("unexpected early eof")
        }
    }
    let mut total = len(buf)

    let resp = "HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 3\r\n\r\n431"
    let resp_len = resp.byte_len()
    let mut off = 0
    while off < resp_len and time.monotonic_ns() < deadline {
        let w = s.write_from(resp, off)
        if w is Err {
            if not w.would_block() {
                return Err(w)
            }
        } else {
            off += w
        }
    }
    s.shutdown_write()?

    let mut eof = False
    while not eof and time.monotonic_ns() < deadline {
        buf.clear()
        let n = s.read_into(buf, 4096)
        if n is Err {
            if not n.would_block() {
                return Err(n)
            }
        } else if n == 0 {
            eof = True
        } else {
            total += n
        }
    }
    s.close()
    print("drained:", total)
    return Ok(None)
}
"#;

#[cfg(unix)]
#[test]
fn shutdown_write_half_close_with_unread_bytes_delivers_response_without_rst() {
    let scratch = Scratch::new("net-half-close-unread");
    let bin = compile_native("half_close_unread", HALF_CLOSE_UNREAD_SRC, scratch.path());
    let mut child = spawn_net_child(&bin, &[], Stdio::null());
    let out_rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));
    let addr = recv_line(&out_rx, "local_addr").trim().to_string();

    let mut peer = TcpStream::connect(&addr).expect("connect to server");
    peer.set_read_timeout(Some(HARD_TIMEOUT))
        .expect("set read timeout");
    let mut writer = peer.try_clone().expect("clone tcp stream");

    const PAYLOAD_LEN: usize = 96 * 1024;
    let writer_thread = std::thread::spawn(move || {
        let payload = vec![b'A'; PAYLOAD_LEN];
        writer.write_all(&payload).expect("write 96 KiB request");
        writer.shutdown(Shutdown::Write).expect("shutdown write");
    });

    let mut resp = Vec::new();
    peer.read_to_end(&mut resp)
        .expect("must read complete response without ECONNRESET");
    assert_eq!(
        resp,
        b"HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 3\r\n\r\n431"
    );
    writer_thread.join().expect("writer thread");
    drop(peer);

    assert_eq!(
        recv_line(&out_rx, "drained"),
        format!("drained: {PAYLOAD_LEN}\n")
    );
    assert_eq!(child.wait_within(HARD_TIMEOUT).code(), Some(0));
}

// -- SO_LINGER RST -> connection reset / broken pipe, never SIGPIPE ---------

const RST_SERVER_SRC: &str = r#"
import std.io
import std.net
import std.time

fn main() -> Result<None, io.IoError> {
    let ln = net.listen("127.0.0.1:0")?
    print(ln.local_addr()?)
    io.flush()

    let deadline = time.monotonic_ns() + 3_000_000_000
    let mut srv: net.TcpStream | None = None
    while srv is None and time.monotonic_ns() < deadline {
        let a = ln.accept()
        if a is Ok {
            srv = a
        } else if not a.would_block() {
            return Err(a)
        }
    }
    ln.close()

    let s = srv
    if s is None {
        panic("accept timeout")
    }
    let _ = s.write("go\n")?
    let buf = bytes()
    let mut saw = ""
    while time.monotonic_ns() < deadline {
        buf.clear()
        let r = s.read_into(buf, 64)
        if r is Err {
            if not r.would_block() {
                saw = r.message()
                break
            }
        } else if r == 0 {
            let w = s.write("after-close")
            if w is Err {
                if not w.would_block() {
                    saw = w.message()
                    break
                }
            }
        }
    }
    s.close()
    print(saw)
    return Ok(None)
}
"#;

#[cfg(unix)]
#[test]
fn so_linger_rst_reports_io_error_without_sigpipe() {
    let scratch = Scratch::new("net-rst");
    let bin = compile_native("rst_check", RST_SERVER_SRC, scratch.path());
    let mut child = spawn_net_child(&bin, &[], Stdio::null());
    let out_rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));
    let addr = recv_line(&out_rx, "local_addr").trim().to_string();

    let mut peer = TcpStream::connect(&addr).expect("connect to rst server");
    peer.set_read_timeout(Some(HARD_TIMEOUT))
        .expect("set read timeout");
    let mut go = [0u8; 3];
    peer.read_exact(&mut go).expect("read go");
    assert_eq!(&go, b"go\n");

    set_linger_zero(&peer);
    drop(peer);

    let err_line = recv_line(&out_rx, "rst error").trim().to_string();
    assert!(
        err_line.ends_with(": connection reset") || err_line.ends_with(": broken pipe"),
        "expected connection reset or broken pipe after RST, got: {err_line}"
    );
    let status = child.wait_within(HARD_TIMEOUT);
    assert_eq!(status.code(), Some(0), "must exit 0 without SIGPIPE");
}

// -- IPv6 loopback (when host supports ::1) ---------------------------------

#[cfg(unix)]
#[test]
fn ipv6_loopback_roundtrip_if_available() {
    let Ok(probe) = TcpListener::bind("[::1]:0") else {
        return;
    };
    drop(probe);

    let scratch = Scratch::new("net-ipv6");
    let src = r#"
import std.io
import std.net
import std.time

fn main() -> Result<None, io.IoError> {
    let ln = net.listen("[::1]:0")?
    let addr = ln.local_addr()?
    print(addr.startswith("[::1]:"))
    let client = net.connect(addr, 3000)?
    let deadline = time.monotonic_ns() + 3_000_000_000
    let mut srv: net.TcpStream | None = None
    while srv is None and time.monotonic_ns() < deadline {
        let a = ln.accept()
        if a is Ok {
            srv = a
        } else if not a.would_block() {
            return Err(a)
        }
    }
    ln.close()
    let s = srv
    if s is None {
        panic("accept timeout")
    }
    let _ = client.write("v6ok")?
    client.shutdown_write()?
    let buf = bytes()
    let mut done = False
    while not done and time.monotonic_ns() < deadline {
        let n = s.read_into(buf, 32)
        if n is Err {
            if not n.would_block() {
                return Err(n)
            }
        } else if n == 0 {
            done = True
        }
    }
    print(buf.decode().expect("utf-8"))
    s.close()
    client.close()
    return Ok(None)
}
"#;
    let bin = compile_native("ipv6_loopback", src, scratch.path());
    let (code, stdout, stderr) = run_child_stdout(&bin, &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "True\nv6ok\n");
}

// -- Single-binary dynamic dependency check (check_binary_deps) -------------

#[cfg(unix)]
#[test]
fn std_net_binary_has_no_extra_dynamic_dependencies() {
    ensure_runtime_lib();
    let scratch = Scratch::new("net-deps");
    let src = r#"
import std.io
import std.net

fn main() -> Result<None, io.IoError> {
    let ln = net.listen("127.0.0.1:0")?
    let _ = ln.local_addr()?
    ln.close()
    return Ok(None)
}
"#;
    let artifact = compile_source(
        "net_deps.ty",
        src,
        &BuildOptions {
            output: Some(scratch.join("net_deps")),
            ..BuildOptions::default()
        },
    )
    .expect("std.net binary must satisfy check_binary_deps allowlist");
    assert!(artifact.binary().is_file());
}

// -- Wasm CLI diagnostics & opaque comparison help gating -------------------

#[test]
fn wasm_cli_rejects_std_net_and_picks_first_use_help() {
    let scratch = Scratch::new("net-wasm-diag");

    let direct = scratch.join("direct.ty");
    std::fs::write(
        &direct,
        "import std.net\n\nfn main() {\n    let _ = net.listen(\"127.0.0.1:0\")\n}\n",
    )
    .expect("write direct.ty");
    let err = compile_path_to_wasm(&direct).expect_err("std.net must fail on wasm");
    let rendered = err.to_string();
    assert!(
        rendered.contains("`std.net` is only available on the native target"),
        "got:\n{rendered}"
    );
    assert!(
        rendered.contains("network sockets cannot be used in a WebAssembly program; build a native binary with `typhoon build"),
        "got:\n{rendered}"
    );

    let item = scratch.join("item.ty");
    std::fs::write(
        &item,
        "import std.net.listen as bind\n\nfn main() {\n    let _ = bind(\"127.0.0.1:0\")\n}\n",
    )
    .expect("write item.ty");
    let item_err = compile_path_to_wasm(&item).expect_err("std.net item import must fail on wasm");
    let item_rendered = item_err.to_string();
    assert!(
        item_rendered.contains("`std.net.listen` is only available on the native target"),
        "got:\n{item_rendered}"
    );
    assert!(
        item_rendered.contains("native-only standard library item"),
        "got:\n{item_rendered}"
    );
    assert!(
        item_rendered.contains("network sockets cannot be used in a WebAssembly program"),
        "got:\n{item_rendered}"
    );

    let sig_first = scratch.join("sig_first.ty");
    std::fs::write(
        &sig_first,
        "import std.signal\nimport std.net\n\nfn main() {\n    signal.catch_shutdown()\n    let _ = net.listen(\"127.0.0.1:0\")\n}\n",
    )
    .expect("write sig_first.ty");
    let sig_err = compile_path(
        &sig_first,
        &BuildOptions {
            target: Target::Wasm,
            ..BuildOptions::default()
        },
    )
    .expect_err("mixed native-only must fail on wasm");
    let sig_rendered = sig_err.to_string();
    assert!(
        sig_rendered.contains("`std.signal` is only available on the native target"),
        "got:\n{sig_rendered}"
    );
    assert!(
        sig_rendered.contains("signals cannot be delivered to a WebAssembly program"),
        "got:\n{sig_rendered}"
    );
    assert!(
        sig_rendered.contains("the program uses native-only items at 3 more places"),
        "got:\n{sig_rendered}"
    );
}

#[test]
fn tcp_stream_eq_error_omits_io_error_message_help() {
    let scratch = Scratch::new("net-eq-help");
    let file = scratch.join("eq.ty");
    std::fs::write(
        &file,
        "import std.net\n\nfn cmp(a: net.TcpStream, b: net.TcpStream) -> bool {\n    return a == b\n}\n\nfn main() {}\n",
    )
    .expect("write eq.ty");
    let err = check_path(&file).expect_err("TcpStream == TcpStream must fail");
    let rendered = err.to_string();
    assert!(
        rendered.contains("`std.net.TcpStream` values cannot be compared with `==`"),
        "got:\n{rendered}"
    );
    assert!(
        !rendered.contains(".message()"),
        "TcpStream comparison error must not suggest `.message()`:\n{rendered}"
    );
}
