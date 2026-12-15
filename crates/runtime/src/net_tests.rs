//! Unit tests for `std.net` TCP runtime (RFC-0013 §4.11 #3).

use std::io;
use std::net::SocketAddr;

use super::sys::{NetErrKind, net_error, parse_socket_addr};
use super::{
    TyTcpListener, TyTcpStream, ty_net_connect, ty_net_listen, ty_net_listener_accept,
    ty_net_listener_close, ty_net_listener_local_addr, ty_net_stream_close,
    ty_net_stream_peer_addr, ty_net_stream_read_into, ty_net_stream_shutdown_write,
    ty_net_stream_write_from,
};
use crate::io::{IoErrKind, TyIoError};
use crate::str_build::str_from_utf8_lossy;
use crate::{str_bytes, ty_list_new};

#[cfg(unix)]
use super::sys::{
    accept_loop_with, addr_to_sockaddr, connect_err_kind, is_transient_accept_errno,
    map_post_accept_errno, net_err_kind, poll_connect_with, retry_eintr_with, sockaddr_to_addr,
};

fn make_ty_str(s: &str) -> *mut u8 {
    str_from_utf8_lossy(s.as_bytes())
}

fn read_ty_str(ptr: *const u8) -> String {
    // SAFETY: `ptr` is a valid Typhoon `str` allocated by the runtime.
    let bytes = unsafe { str_bytes(ptr) };
    String::from_utf8(bytes.to_vec()).expect("runtime string must be valid UTF-8")
}

fn read_err(err: *mut TyIoError) -> (i64, String) {
    assert!(!err.is_null(), "expected non-null TyIoError");
    // SAFETY: `err` is a valid `TyIoError` allocated by `net_error`.
    unsafe { ((*err).kind, read_ty_str((*err).message)) }
}

#[cfg(unix)]
fn get_sockopt_int(fd: libc::c_int, level: libc::c_int, optname: libc::c_int) -> libc::c_int {
    let mut val: libc::c_int = 0;
    let mut optlen = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `val` and `optlen` are valid writable out-parameters.
    let rc = unsafe { libc::getsockopt(fd, level, optname, (&raw mut val).cast(), &mut optlen) };
    assert_eq!(rc, 0, "getsockopt({level}, {optname}) failed");
    val
}

#[cfg(unix)]
fn assert_nonblock_and_cloexec(fd: libc::c_int) {
    assert!(fd >= 0);
    // SAFETY: `fd` is an open socket descriptor.
    assert_ne!(
        unsafe { libc::fcntl(fd, libc::F_GETFL) } & libc::O_NONBLOCK,
        0
    );
    // SAFETY: `fd` is an open socket descriptor.
    assert_ne!(
        unsafe { libc::fcntl(fd, libc::F_GETFD) } & libc::FD_CLOEXEC,
        0
    );
}

#[cfg(unix)]
fn open_loopback_listener(addr: &str) -> (*mut TyTcpListener, *mut u8, String) {
    let addr_in = make_ty_str(addr);
    let mut ln_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `addr_in` is a valid Typhoon `str` and `ln_ptr` is a writable pointer slot.
    let err = unsafe { ty_net_listen(addr_in, &mut ln_ptr) };
    assert!(err.is_null(), "listen({addr}) failed");
    let ln = ln_ptr as *mut TyTcpListener;
    let mut bound_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `ln` is valid and `bound_ptr` is a writable pointer slot.
    assert!(unsafe { ty_net_listener_local_addr(ln, &mut bound_ptr) }.is_null());
    let bound = read_ty_str(bound_ptr);
    (ln, bound_ptr, bound)
}

#[cfg(unix)]
fn accept_with_retry(ln: *mut TyTcpListener) -> *mut TyTcpStream {
    let mut server_ptr: *mut u8 = std::ptr::null_mut();
    for _ in 0..50 {
        // SAFETY: `ln` is a valid open `TyTcpListener`.
        let e = unsafe { ty_net_listener_accept(ln, &mut server_ptr) };
        if e.is_null() {
            return server_ptr as *mut TyTcpStream;
        }
        let (k, _) = read_err(e);
        assert_eq!(k, 7);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("accept did not receive client");
}

#[cfg(unix)]
fn open_loopback_pair() -> (
    *mut TyTcpListener,
    *mut TyTcpStream,
    *mut TyTcpStream,
    String,
) {
    let (ln, bound_ptr, bound) = open_loopback_listener("127.0.0.1:0");
    let mut client_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `bound_ptr` is a valid Typhoon `str`.
    let conn_err = unsafe { ty_net_connect(bound_ptr, 2000, &mut client_ptr) };
    assert!(conn_err.is_null(), "connect failed");
    let client = client_ptr as *mut TyTcpStream;
    let server = accept_with_retry(ln);
    (ln, client, server, bound)
}

#[cfg(unix)]
fn assert_stream_options(stream: *mut TyTcpStream) {
    // SAFETY: `stream` is an open `TyTcpStream`.
    let sfd = unsafe { (*stream).fd };
    assert_nonblock_and_cloexec(sfd);
    assert_ne!(
        get_sockopt_int(sfd, libc::IPPROTO_TCP, libc::TCP_NODELAY),
        0,
        "TCP_NODELAY must be enabled"
    );
    #[cfg(target_os = "macos")]
    assert_ne!(
        get_sockopt_int(sfd, libc::SOL_SOCKET, libc::SO_NOSIGPIPE),
        0,
        "SO_NOSIGPIPE must be enabled on macOS"
    );
}

#[test]
fn ty_io_error_kind_offset_is_zero() {
    assert_eq!(std::mem::offset_of!(TyIoError, kind), 0);
    let wb = net_error("accept", NetErrKind::WouldBlock, b"127.0.0.1:80");
    let (kind, msg) = read_err(wb);
    assert_eq!(kind, 7);
    assert_eq!(msg, "accept 127.0.0.1:80: would block");
    // SAFETY: `wb` is valid and `kind` lives at offset 0.
    let raw_kind = unsafe { *(wb as *const i64) };
    assert_eq!(raw_kind, 7);
}

#[test]
fn parse_socket_addr_accepts_literals_and_rejects_invalid() {
    assert_eq!(
        parse_socket_addr(b"127.0.0.1:0").map(|a| a.to_string()),
        Some("127.0.0.1:0".to_string())
    );
    assert_eq!(
        parse_socket_addr(b"0.0.0.0:8080").map(|a| a.to_string()),
        Some("0.0.0.0:8080".to_string())
    );
    assert_eq!(
        parse_socket_addr(b"[::1]:8080").map(|a| a.to_string()),
        Some("[::1]:8080".to_string())
    );
    assert_eq!(
        parse_socket_addr(b"[0:0:0:0:0:0:0:1]:9000").map(|a| a.to_string()),
        Some("[::1]:9000".to_string())
    );

    for bad in [
        &b""[..],
        b"localhost:80",
        b"example.com:443",
        b"127.0.0.1",
        b"127.0.0.1:70000",
        b"127.0.0.1:-1",
        b" 127.0.0.1:80",
        b"127.0.0.1:80 ",
        b"127.0.0.1:80\0",
        b"::1:8080",
        b"[::1]",
        &[0xff, 0xfe],
    ] {
        assert_eq!(parse_socket_addr(bad), None, "should reject {bad:?}");
    }
}

#[cfg(unix)]
#[test]
fn sockaddr_roundtrip_v4_and_v6() {
    for text in [
        "127.0.0.1:8080",
        "0.0.0.0:0",
        "[::1]:443",
        "[2001:db8::1]:12345",
    ] {
        let addr: SocketAddr = text.parse().expect("valid test literal");
        let (storage, len) = addr_to_sockaddr(addr);
        let decoded = sockaddr_to_addr(&storage, len).expect("must decode back");
        assert_eq!(decoded, addr);
        assert_eq!(decoded.to_string(), text);
    }
}

#[cfg(unix)]
#[test]
fn net_err_kind_maps_network_errnos_and_stays_isolated_from_io_err_kind() {
    assert_eq!(net_err_kind(libc::EACCES), NetErrKind::PermissionDenied);
    assert_eq!(net_err_kind(libc::EPERM), NetErrKind::PermissionDenied);
    assert_eq!(net_err_kind(libc::EAGAIN), NetErrKind::WouldBlock);
    assert_eq!(net_err_kind(libc::EWOULDBLOCK), NetErrKind::WouldBlock);
    assert_eq!(net_err_kind(libc::ECONNRESET), NetErrKind::ConnectionReset);
    assert_eq!(
        net_err_kind(libc::ECONNABORTED),
        NetErrKind::ConnectionReset
    );
    assert_eq!(net_err_kind(libc::EPIPE), NetErrKind::BrokenPipe);
    assert_eq!(net_err_kind(libc::EADDRINUSE), NetErrKind::AddressInUse);
    assert_eq!(
        net_err_kind(libc::ECONNREFUSED),
        NetErrKind::ConnectionRefused
    );
    assert_eq!(net_err_kind(libc::ETIMEDOUT), NetErrKind::TimedOut);
    assert_eq!(net_err_kind(libc::EMFILE), NetErrKind::Other);
    assert_eq!(net_err_kind(libc::ENFILE), NetErrKind::Other);
    assert_eq!(net_err_kind(libc::EADDRNOTAVAIL), NetErrKind::Other);

    // L2: `connect` maps EAGAIN/EWOULDBLOCK to Other (never would block).
    assert_eq!(connect_err_kind(libc::EAGAIN), NetErrKind::Other);
    assert_eq!(connect_err_kind(libc::EWOULDBLOCK), NetErrKind::Other);
    assert_eq!(
        connect_err_kind(libc::ECONNREFUSED),
        NetErrKind::ConnectionRefused
    );

    // RFC-0013 §4.5 #2: `IoErrKind::from_io_error` must remain untouched.
    for errno in [
        libc::EAGAIN,
        libc::ECONNRESET,
        libc::EPIPE,
        libc::EADDRINUSE,
        libc::ECONNREFUSED,
        libc::ETIMEDOUT,
    ] {
        let os_err = io::Error::from_raw_os_error(errno);
        assert_eq!(
            IoErrKind::from_io_error(&os_err),
            IoErrKind::Other,
            "IoErrKind::from_io_error must still map errno {errno} to Other"
        );
    }
}

#[cfg(unix)]
#[test]
fn accept_transient_absorption_and_post_accept_rst_mapping() {
    assert!(is_transient_accept_errno(libc::EINTR));
    assert!(is_transient_accept_errno(libc::ECONNABORTED));
    assert_eq!(map_post_accept_errno(libc::EINVAL), libc::ECONNABORTED);
    assert_eq!(map_post_accept_errno(libc::ECONNRESET), libc::ECONNABORTED);
    assert_eq!(map_post_accept_errno(libc::EMFILE), libc::EMFILE);
    #[cfg(target_os = "linux")]
    for errno in [
        libc::ENETDOWN,
        libc::EPROTO,
        libc::ENOPROTOOPT,
        libc::EHOSTDOWN,
        libc::ENONET,
        libc::EHOSTUNREACH,
        libc::EOPNOTSUPP,
        libc::ENETUNREACH,
    ] {
        assert!(
            is_transient_accept_errno(errno),
            "errno {errno} must be absorbed"
        );
    }
    for errno in [
        libc::EAGAIN,
        libc::EMFILE,
        libc::ENFILE,
        libc::ENOBUFS,
        libc::ENOMEM,
    ] {
        assert!(
            !is_transient_accept_errno(errno),
            "errno {errno} must not be absorbed"
        );
    }

    let mut seq = vec![
        Err(libc::EINTR),
        Err(map_post_accept_errno(libc::EINVAL)),
        Err(libc::ECONNABORTED),
        Ok(42),
    ]
    .into_iter();
    assert_eq!(accept_loop_with(|| seq.next().unwrap()), Ok(42));

    let mut emfile = vec![Err::<i32, _>(libc::ECONNABORTED), Err(libc::EMFILE)].into_iter();
    assert_eq!(
        accept_loop_with(|| emfile.next().unwrap()),
        Err(NetErrKind::Other)
    );

    let mut empty = vec![Err::<i32, _>(libc::EINTR), Err(libc::EAGAIN)].into_iter();
    assert_eq!(
        accept_loop_with(|| empty.next().unwrap()),
        Err(NetErrKind::WouldBlock)
    );
}

#[cfg(unix)]
#[test]
fn retry_eintr_and_poll_connect_paths() {
    let mut seq = vec![Err(libc::EINTR), Err(libc::EINTR), Ok(7i64)].into_iter();
    assert_eq!(retry_eintr_with(|| seq.next().unwrap()), Ok(7));

    let mut fail = vec![Err::<i64, _>(libc::EINTR), Err(libc::EPIPE)].into_iter();
    assert_eq!(
        retry_eintr_with(|| fail.next().unwrap()),
        Err(NetErrKind::BrokenPipe)
    );

    let mut polls = vec![Err(libc::EINTR), Ok(1)].into_iter();
    assert_eq!(
        poll_connect_with(500, |_| polls.next().unwrap(), || Ok(0)),
        Ok(())
    );

    assert_eq!(
        poll_connect_with(500, |_| Ok(1), || Ok(libc::ECONNREFUSED)),
        Err(NetErrKind::ConnectionRefused)
    );
    assert_eq!(
        poll_connect_with(
            0,
            |ms| {
                assert_eq!(ms, 0);
                Ok(0)
            },
            || Ok(0)
        ),
        Err(NetErrKind::TimedOut)
    );

    // Overflowing timeout falls back to `c_int::MAX` without panicking.
    let huge = super::sys::MonotonicDeadline::after_ms(i64::MAX);
    assert_eq!(huge.remaining_poll_ms(), Some(libc::c_int::MAX));
    let zero = super::sys::MonotonicDeadline::after_ms(0);
    assert_eq!(zero.remaining_poll_ms(), None);
    let short = super::sys::MonotonicDeadline::after_ms(500);
    assert!(matches!(short.remaining_poll_ms(), Some(1..=500)));
}

#[cfg(unix)]
#[test]
fn loopback_listener_options_and_addr_in_use() {
    let (ln, bound_ptr, bound) = open_loopback_listener("127.0.0.1:0");
    assert!(bound.starts_with("127.0.0.1:"), "got {bound}");

    // SAFETY: `ln` is a valid open `TyTcpListener`.
    let ln_fd = unsafe { (*ln).fd };
    assert_nonblock_and_cloexec(ln_fd);
    assert_ne!(
        get_sockopt_int(ln_fd, libc::SOL_SOCKET, libc::SO_REUSEADDR),
        0,
        "SO_REUSEADDR must be enabled"
    );

    let mut dup_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `bound_ptr` is a valid Typhoon `str`.
    let (dup_kind, dup_msg) = read_err(unsafe { ty_net_listen(bound_ptr, &mut dup_ptr) });
    assert_eq!(dup_kind, 10, "expected address in use, got {dup_msg}");
    assert!(dup_msg.ends_with(": address in use"), "got {dup_msg}");

    let mut s_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `ln` is valid.
    let (wb_kind, wb_msg) = read_err(unsafe { ty_net_listener_accept(ln, &mut s_ptr) });
    assert_eq!(wb_kind, 7, "got {wb_msg}");

    // SAFETY: `ln` is valid.
    unsafe { ty_net_listener_close(ln) };
}

#[cfg(unix)]
#[test]
fn loopback_roundtrip_io_and_shutdown() {
    let (ln, client, server, bound) = open_loopback_pair();
    assert_stream_options(client);
    assert_stream_options(server);

    let mut peer_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `client` is valid.
    assert!(unsafe { ty_net_stream_peer_addr(client, &mut peer_ptr) }.is_null());
    assert_eq!(read_ty_str(peer_ptr), bound);

    let payload = b"xxping";
    let mut written: i64 = -1;
    // SAFETY: `client` is valid and `payload` has 6 readable bytes.
    assert!(
        unsafe { ty_net_stream_write_from(client, payload.as_ptr(), 6, 2, &mut written) }.is_null()
    );
    assert_eq!(written, 4);
    // SAFETY: `client` is valid.
    assert!(unsafe { ty_net_stream_shutdown_write(client) }.is_null());

    let buf = ty_list_new(1, 1, 0);
    let mut got_eof = false;
    for _ in 0..50 {
        let mut n: i64 = -1;
        // SAFETY: `server` and `buf` are valid.
        let e = unsafe { ty_net_stream_read_into(server, buf, 64, &mut n) };
        if e.is_null() {
            if n == 0 {
                got_eof = true;
                break;
            }
        } else {
            assert_eq!(read_err(e).0, 7);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    assert!(got_eof, "server did not observe EOF after shutdown_write");
    // SAFETY: `buf` is a well-formed `bytes` `TyList`.
    assert_eq!(unsafe { crate::bytes::bytes_slice(buf) }, b"ping");

    // SAFETY: all handles are valid.
    unsafe {
        ty_net_stream_close(server);
        ty_net_stream_close(client);
        ty_net_listener_close(ln);
    }
}

#[cfg(unix)]
#[test]
fn loopback_closed_handle_errors() {
    let (ln, client, server, _) = open_loopback_pair();
    // SAFETY: all handles are valid; double close must be a no-op.
    unsafe {
        ty_net_stream_close(server);
        ty_net_stream_close(server);
        ty_net_stream_close(client);
        ty_net_listener_close(ln);
        ty_net_listener_close(ln);
    }

    let buf = ty_list_new(1, 1, 0);
    let mut out_n: i64 = 0;
    let mut out_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: closed handles must return `other error` without touching an fd.
    unsafe {
        assert_eq!(
            read_err(ty_net_stream_read_into(server, buf, 4, &mut out_n)),
            (6, "read socket: other error".to_string())
        );
        assert_eq!(
            read_err(ty_net_stream_write_from(
                server,
                b"x".as_ptr(),
                1,
                0,
                &mut out_n
            )),
            (6, "write socket: other error".to_string())
        );
        assert_eq!(
            read_err(ty_net_stream_shutdown_write(server)),
            (6, "shutdown socket: other error".to_string())
        );
        assert_eq!(
            read_err(ty_net_stream_peer_addr(server, &mut out_ptr)),
            (6, "addr socket: other error".to_string())
        );
        assert_eq!(
            read_err(ty_net_listener_accept(ln, &mut out_ptr)),
            (6, "accept socket: other error".to_string())
        );
        assert_eq!(
            read_err(ty_net_listener_local_addr(ln, &mut out_ptr)),
            (6, "addr socket: other error".to_string())
        );
    }
}

#[cfg(unix)]
#[test]
fn ipv6_v6only_option_and_rejects_ipv4_client() {
    let Ok(probe) = std::net::TcpListener::bind("[::]:0") else {
        return;
    };
    drop(probe);

    let (ln, _, bound) = open_loopback_listener("[::]:0");
    // SAFETY: `ln` is a valid open IPv6 `TyTcpListener`.
    let ln_fd = unsafe { (*ln).fd };
    assert_ne!(
        get_sockopt_int(ln_fd, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY),
        0,
        "IPV6_V6ONLY must be enabled on IPv6 listeners"
    );

    let port = bound
        .parse::<SocketAddr>()
        .expect("valid bound v6 addr")
        .port();
    let v4_target = make_ty_str(&format!("127.0.0.1:{port}"));
    let mut out_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `v4_target` is a valid Typhoon `str`.
    let err = unsafe { ty_net_connect(v4_target, 1000, &mut out_ptr) };
    let (kind, msg) = read_err(err);
    assert_eq!(
        kind, 11,
        "IPv4 connect to [::] with IPV6_V6ONLY=1 must be refused: {msg}"
    );

    // SAFETY: `ln` is valid.
    unsafe { ty_net_listener_close(ln) };
}

/// Verifies per-socket `MSG_NOSIGNAL` (Linux) and `SO_NOSIGPIPE` (macOS) even
/// when process-wide `SIGPIPE` has default disposition (`SIG_DFL`) and
/// `ty_rt_init` has not been called (RFC-0013 §4.5 #4, §4.11 #3).
#[cfg(unix)]
#[test]
fn per_socket_nosigpipe_survives_default_sigpipe_disposition() {
    if std::env::var_os("TYPHOON_NET_SIGPIPE_CHILD").is_some() {
        // Rust's libtest startup resets SIGPIPE to SIG_IGN before entering this
        // test function, so restore SIG_DFL here (safe because `--exact` runs
        // only this single test in the child process).
        // SAFETY: Setting `SIGPIPE` to `SIG_DFL` is valid on Unix.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        }
        let (ln, client, server, _) = open_loopback_pair();
        // SAFETY: `server` is a valid open `TyTcpStream`.
        unsafe { ty_net_stream_close(server) };
        let chunk = [b'z'; 4096];
        let mut saw_broken_pipe = false;
        for _ in 0..200 {
            let mut written: i64 = 0;
            // SAFETY: `client` is valid and `chunk` has 4096 readable bytes.
            let err = unsafe {
                ty_net_stream_write_from(
                    client,
                    chunk.as_ptr(),
                    chunk.len() as i64,
                    0,
                    &mut written,
                )
            };
            if !err.is_null() {
                let (kind, _) = read_err(err);
                // Keep writing past an initial `ECONNRESET` (kind 8) until the
                // kernel hits `EPIPE` (kind 9), which is the write that raises
                // `SIGPIPE` if per-socket `MSG_NOSIGNAL`/`SO_NOSIGPIPE` is missing.
                if kind == 9 {
                    saw_broken_pipe = true;
                    break;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // SAFETY: handles are valid.
        unsafe {
            ty_net_stream_close(client);
            ty_net_listener_close(ln);
        }
        assert!(saw_broken_pipe, "expected broken pipe (EPIPE)");
        return;
    }

    let exe = std::env::current_exe().expect("test binary path");
    let output = std::process::Command::new(exe)
        .args([
            "--exact",
            "net::tests::per_socket_nosigpipe_survives_default_sigpipe_disposition",
            "--nocapture",
        ])
        .env("TYPHOON_NET_SIGPIPE_CHILD", "1")
        .output()
        .expect("spawn sigpipe child test");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success() && stdout.contains("1 passed"),
        "child failed or ran 0 tests (likely SIGPIPE without MSG_NOSIGNAL/SO_NOSIGPIPE): {:?}\nstdout: {}\nstderr: {}",
        output.status,
        stdout,
        stderr,
    );
}
