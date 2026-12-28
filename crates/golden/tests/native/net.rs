//! Tests of the RFC-0013 `std.net` TCP listener and stream (§4.11 #2):
//! `connect` errors (invalid address, connection refused, timed out), queued
//! peer-RST absorption on `accept`, `shutdown_write()` half-close with unread
//! peer bytes, `SO_LINGER` RST without `SIGPIPE`, IPv6 `[::1]:0`, the shared
//! libraries of a program, and the diagnostic of an opaque comparison.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::compiler::Compiler;
use crate::deps;
use crate::proc::{KillOnDrop, run_text, spawn_with_default_signals};
use crate::run::{Test, tests};
use crate::scratch::Scratch;
use crate::streams::{Lines, recv_line as recv_line_within, spawn_line_reader};

/// The tests of this file.
pub(super) fn tests() -> Vec<Test> {
    let mut tests = tests![
        connect_errors_invalid_refused_and_timed_out,
        accept_absorbs_queued_peer_rst_and_accepts_next_client,
        shutdown_write_half_close_with_unread_bytes_delivers_response_without_rst,
        so_linger_rst_reports_io_error_without_sigpipe,
        std_net_binary_has_no_extra_dynamic_dependencies,
        tcp_stream_eq_error_omits_io_error_message_help,
    ];
    // Not a test that passes without having tested anything.
    if TcpListener::bind("[::1]:0").is_ok() {
        tests.extend(tests![ipv6_loopback_roundtrip]);
    } else {
        eprintln!("note: left out net/ipv6_loopback_roundtrip: this host has no `[::1]`");
    }
    tests
}

const HARD_TIMEOUT: Duration = Duration::from_secs(5);

fn recv_line(rx: &Lines, label: &str) -> String {
    recv_line_within(rx, HARD_TIMEOUT, label)
}

/// Spawns `bin` with `SIGINT` and `SIGTERM` reset to `SIG_DFL` so background
/// runner environments that ignore signals do not affect child behavior.
fn spawn_net_child(bin: &Path, args: &[&str], stdin: Stdio) -> KillOnDrop {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(stdin)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    spawn_with_default_signals(&mut cmd, None)
}

fn run_child_stdout(bin: &Path, args: &[&str]) -> (i32, String, String) {
    run_text(Command::new(bin).args(args), HARD_TIMEOUT)
}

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

fn sockaddr_v4(addr: SocketAddrV4) -> libc::sockaddr_in {
    // SAFETY: An all-zero byte pattern is a valid representation of `libc::sockaddr_in`.
    let mut sa: libc::sockaddr_in = unsafe { std::mem::zeroed() };
    #[cfg(target_os = "macos")]
    {
        sa.sin_len = size_of::<libc::sockaddr_in>() as u8;
    }
    sa.sin_family = libc::AF_INET as libc::sa_family_t;
    sa.sin_port = addr.port().to_be();
    sa.sin_addr = libc::in_addr {
        s_addr: u32::from_ne_bytes(addr.ip().octets()),
    };
    sa
}

/// A new TCP socket, which the children of other tests do not inherit: they
/// may start at any time. Without `SOCK_CLOEXEC`, one that starts right between
/// the two calls still does.
fn new_socket() -> OwnedFd {
    #[cfg(target_os = "linux")]
    let kind = libc::SOCK_STREAM | libc::SOCK_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let kind = libc::SOCK_STREAM;
    // SAFETY: `socket(2)` takes integer constants.
    let raw = unsafe { libc::socket(libc::AF_INET, kind, 0) };
    assert!(raw >= 0, "socket: {}", std::io::Error::last_os_error());
    // SAFETY: `raw` is a newly created open socket owned exclusively here.
    let socket = unsafe { OwnedFd::from_raw_fd(raw) };
    // SAFETY: `raw` is open, and `F_SETFD` takes one `c_int`.
    let rc = unsafe { libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) };
    assert_eq!(rc, 0, "fcntl(F_SETFD) failed");
    socket
}

/// A socket at a free port of the loopback that does not listen yet, and its
/// address.
fn bound_socket() -> (SocketAddrV4, OwnedFd) {
    let socket = new_socket();
    let sa = sockaddr_v4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0));
    let len = size_of::<libc::sockaddr_in>() as libc::socklen_t;
    // SAFETY: `sa` is a valid `sockaddr_in` and `socket` is open.
    let rc = unsafe { libc::bind(socket.as_raw_fd(), (&raw const sa).cast(), len) };
    assert_eq!(rc, 0, "bind: {}", std::io::Error::last_os_error());
    let bound = TcpListener::from(socket);
    match bound.local_addr().expect("local addr") {
        SocketAddr::V4(addr) => (addr, bound.into()),
        other => panic!("bound to {other} instead of an IPv4 address"),
    }
}

/// An address of the loopback that refuses connections, and the two ends of a
/// connection whose listener is closed: as long as they are open, no server of
/// another test gets the port. A socket that is only bound would keep it, too,
/// but macOS does not answer there at all.
fn refusing_address() -> (SocketAddr, [TcpStream; 2]) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("listen");
    let addr = listener.local_addr().expect("local addr");
    let client = TcpStream::connect(addr).expect("connect");
    let (server, _) = listener.accept().expect("accept");
    (addr, [client, server])
}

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
fn open_stalled_loopback_listener() -> Option<(SocketAddrV4, OwnedFd, Vec<OwnedFd>, usize)> {
    let (addr, listen_fd) = bound_socket();
    // SAFETY: `listen_fd` is a bound TCP socket.
    let rc = unsafe { libc::listen(listen_fd.as_raw_fd(), 1) };
    assert_eq!(rc, 0, "listen: {}", std::io::Error::last_os_error());
    let sa = sockaddr_v4(addr);
    let len = size_of::<libc::sockaddr_in>() as libc::socklen_t;
    let mut fillers = Vec::new();
    let mut consecutive_stalled = 0usize;

    for _ in 0..32 {
        let filler = new_socket();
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

fn connect_errors_invalid_refused_and_timed_out(cc: &Compiler) {
    let scratch = Scratch::new("net-connect-errors");
    let src = r#"
import std.env;
import std.net;

fn main() {
    let args = env.args();
    let addr = args[0];
    let timeout_ms = int.parse(args[1]).unwrap();
    let r = net.connect(addr, timeout_ms);
    if r is Ok {
        r.close();
        print("OK");
    } else {
        print(r.would_block());
        print(r.message());
    }
}
"#;
    let bin = cc.build_source("connect_err", src, scratch.path());

    for bad in ["localhost:80", "127.0.0.1", "127.0.0.1:70000"] {
        let (code, stdout, stderr) = run_child_stdout(&bin, &[bad, "500"]);
        assert_eq!(code, 0, "stderr: {stderr}");
        assert_eq!(stdout, format!("False\nconnect {bad}: invalid address\n"));
    }

    let (closed_addr, _connection) = refusing_address();
    let closed_addr = closed_addr.to_string();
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
import std.io;
import std.net;
import std.time;

fn main() -> Result<None, io.IoError> {
    let ln = net.listen("127.0.0.1:0")?;
    print(ln.local_addr()?);
    io.flush();

    let _ = io.read_line()?;
    let first = ln.accept();
    if first is Err {
        print("err:", first.would_block());
    } else {
        first.close();
        let next = ln.accept();
        if next is Err {
            print("ok-then-err:", next.would_block());
        } else {
            next.close();
            print("ok-then-ok");
        }
    }
    io.flush();

    let _ = io.read_line()?;
    let deadline = time.monotonic_ns() + 3_000_000_000;
    let mut srv: net.TcpStream | None = None;
    while srv is None and time.monotonic_ns() < deadline {
        let a = ln.accept();
        if a is Ok {
            srv = a;
        } else if not a.would_block() {
            return Err(a);
        }
    }
    ln.close();
    let s = srv;
    if s is None {
        panic("timeout waiting for second client");
    }
    let _ = s.write("ok")?;
    s.shutdown_write()?;
    s.close();
    print("done");
    return Ok(None);
}
"#;

fn accept_absorbs_queued_peer_rst_and_accepts_next_client(cc: &Compiler) {
    let scratch = Scratch::new("net-accept-rst");
    let bin = cc.build_source("accept_rst", ACCEPT_QUEUED_RST_SRC, scratch.path());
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
    out_rx.assert_end(HARD_TIMEOUT);
}

// -- M2: shutdown_write() half-close with unread peer bytes (no RST) --------

const HALF_CLOSE_UNREAD_SRC: &str = r#"
import std.io;
import std.net;
import std.time;

fn main() -> Result<None, io.IoError> {
    let ln = net.listen("127.0.0.1:0")?;
    print(ln.local_addr()?);
    io.flush();

    let deadline = time.monotonic_ns() + 4_000_000_000;
    let mut srv: net.TcpStream | None = None;
    while srv is None and time.monotonic_ns() < deadline {
        let a = ln.accept();
        if a is Ok {
            srv = a;
        } else if not a.would_block() {
            return Err(a);
        }
    }
    ln.close();
    let s = srv;
    if s is None {
        panic("accept timeout");
    }

    let buf = bytes();
    while len(buf) < 4 and time.monotonic_ns() < deadline {
        let n = s.read_into(buf, 4 - len(buf));
        if n is Err {
            if not n.would_block() {
                return Err(n);
            }
        } else if n == 0 {
            panic("unexpected early eof");
        }
    }
    let mut total = len(buf);

    let resp = "HTTP/1.1 431 Request Header Fields Too Large\r\nContent-Length: 3\r\n\r\n431";
    let resp_len = resp.byte_len();
    let mut off = 0;
    while off < resp_len and time.monotonic_ns() < deadline {
        let w = s.write_from(resp, off);
        if w is Err {
            if not w.would_block() {
                return Err(w);
            }
        } else {
            off += w;
        }
    }
    s.shutdown_write()?;

    let mut eof = False;
    while not eof and time.monotonic_ns() < deadline {
        buf.clear();
        let n = s.read_into(buf, 4096);
        if n is Err {
            if not n.would_block() {
                return Err(n);
            }
        } else if n == 0 {
            eof = True;
        } else {
            total += n;
        }
    }
    s.close();
    print("drained:", total);
    return Ok(None);
}
"#;

fn shutdown_write_half_close_with_unread_bytes_delivers_response_without_rst(cc: &Compiler) {
    let scratch = Scratch::new("net-half-close-unread");
    let bin = cc.build_source("half_close_unread", HALF_CLOSE_UNREAD_SRC, scratch.path());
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
import std.io;
import std.net;
import std.time;

fn main() -> Result<None, io.IoError> {
    let ln = net.listen("127.0.0.1:0")?;
    print(ln.local_addr()?);
    io.flush();

    let deadline = time.monotonic_ns() + 3_000_000_000;
    let mut srv: net.TcpStream | None = None;
    while srv is None and time.monotonic_ns() < deadline {
        let a = ln.accept();
        if a is Ok {
            srv = a;
        } else if not a.would_block() {
            return Err(a);
        }
    }
    ln.close();

    let s = srv;
    if s is None {
        panic("accept timeout");
    }
    let _ = s.write("go\n")?;
    let buf = bytes();
    let mut saw = "";
    while time.monotonic_ns() < deadline {
        buf.clear();
        let r = s.read_into(buf, 64);
        if r is Err {
            if not r.would_block() {
                saw = r.message();
                break;
            }
        } else if r == 0 {
            let w = s.write("after-close");
            if w is Err {
                if not w.would_block() {
                    saw = w.message();
                    break;
                }
            }
        }
    }
    s.close();
    print(saw);
    return Ok(None);
}
"#;

fn so_linger_rst_reports_io_error_without_sigpipe(cc: &Compiler) {
    let scratch = Scratch::new("net-rst");
    let bin = cc.build_source("rst_check", RST_SERVER_SRC, scratch.path());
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
    out_rx.assert_end(HARD_TIMEOUT);
}

// -- IPv6 loopback (when host supports ::1) ---------------------------------

fn ipv6_loopback_roundtrip(cc: &Compiler) {
    let scratch = Scratch::new("net-ipv6");
    let src = r#"
import std.io;
import std.net;
import std.time;

fn main() -> Result<None, io.IoError> {
    let ln = net.listen("[::1]:0")?;
    let addr = ln.local_addr()?;
    print(addr.startswith("[::1]:"));
    let client = net.connect(addr, 3000)?;
    let deadline = time.monotonic_ns() + 3_000_000_000;
    let mut srv: net.TcpStream | None = None;
    while srv is None and time.monotonic_ns() < deadline {
        let a = ln.accept();
        if a is Ok {
            srv = a;
        } else if not a.would_block() {
            return Err(a);
        }
    }
    ln.close();
    let s = srv;
    if s is None {
        panic("accept timeout");
    }
    let _ = client.write("v6ok")?;
    client.shutdown_write()?;
    let buf = bytes();
    let mut done = False;
    while not done and time.monotonic_ns() < deadline {
        let n = s.read_into(buf, 32);
        if n is Err {
            if not n.would_block() {
                return Err(n);
            }
        } else if n == 0 {
            done = True;
        }
    }
    print(buf.decode().expect("utf-8"));
    s.close();
    client.close();
    return Ok(None);
}
"#;
    let bin = cc.build_source("ipv6_loopback", src, scratch.path());
    let (code, stdout, stderr) = run_child_stdout(&bin, &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "True\nv6ok\n");
}

// -- Shared libraries of a program ------------------------------------------

fn std_net_binary_has_no_extra_dynamic_dependencies(cc: &Compiler) {
    let scratch = Scratch::new("net-deps");
    let src = r#"
import std.io;
import std.net;

fn main() -> Result<None, io.IoError> {
    let ln = net.listen("127.0.0.1:0")?;
    let _ = ln.local_addr()?;
    ln.close();
    return Ok(None);
}
"#;
    deps::assert_system_only(&cc.build_source("net_deps", src, scratch.path()));
}

// -- Opaque comparison help gating -------------------------------------------

fn tcp_stream_eq_error_omits_io_error_message_help(cc: &Compiler) {
    let rendered = cc.rejected_source(
        "eq",
        "import std.net;\n\nfn cmp(a: net.TcpStream, b: net.TcpStream) -> bool {\n    return a == b;\n}\n\nfn main() {}\n",
    );
    assert!(
        rendered.contains("`std.net.TcpStream` values cannot be compared with `==`"),
        "got:\n{rendered}"
    );
    assert!(
        !rendered.contains(".message()"),
        "TcpStream comparison error must not suggest `.message()`:\n{rendered}"
    );
}
