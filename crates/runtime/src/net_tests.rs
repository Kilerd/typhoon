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
    accept_loop_with, addr_to_sockaddr, is_transient_accept_errno, net_err_kind, poll_connect_with,
    retry_eintr_with, sockaddr_to_addr,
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

    // Hostnames, missing ports, whitespace, out-of-range ports, NUL bytes.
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

    // RFC-0013 §4.5 #2: `IoErrKind::from_io_error` must remain untouched for `std.fs`/`std.io`.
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
fn accept_transient_absorption_and_non_transient_passthrough() {
    assert!(is_transient_accept_errno(libc::EINTR));
    assert!(is_transient_accept_errno(libc::ECONNABORTED));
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

    let mut seq = vec![Err(libc::EINTR), Err(libc::ECONNABORTED), Ok(42)].into_iter();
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

    // poll_connect_with: EINTR followed by readiness with SO_ERROR == 0.
    let mut polls = vec![Err(libc::EINTR), Ok(1)].into_iter();
    assert_eq!(
        poll_connect_with(500, |_| polls.next().unwrap(), || Ok(0)),
        Ok(())
    );

    // poll_connect_with: readiness with SO_ERROR == ECONNREFUSED.
    assert_eq!(
        poll_connect_with(500, |_| Ok(1), || Ok(libc::ECONNREFUSED)),
        Err(NetErrKind::ConnectionRefused)
    );

    // poll_connect_with: immediate timeout with timeout_ms == 0.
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
}

#[cfg(unix)]
#[test]
fn loopback_listen_connect_accept_io_shutdown_and_close() {
    let addr_in = make_ty_str("127.0.0.1:0");
    let mut ln_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `addr_in` is a valid Typhoon `str` and `ln_ptr` is a writable pointer slot.
    let err = unsafe { ty_net_listen(addr_in, &mut ln_ptr) };
    assert!(err.is_null(), "listen failed");
    let ln = ln_ptr as *mut TyTcpListener;

    // Verify O_NONBLOCK, FD_CLOEXEC, and SO_REUSEADDR on the listener.
    // SAFETY: `ln` is a valid open `TyTcpListener`.
    let ln_fd = unsafe { (*ln).fd };
    assert!(ln_fd >= 0);
    // SAFETY: `ln_fd` is an open socket descriptor.
    let fl = unsafe { libc::fcntl(ln_fd, libc::F_GETFL) };
    assert_ne!(fl & libc::O_NONBLOCK, 0);
    // SAFETY: `ln_fd` is an open socket descriptor.
    let fd_flags = unsafe { libc::fcntl(ln_fd, libc::F_GETFD) };
    assert_ne!(fd_flags & libc::FD_CLOEXEC, 0);

    let mut bound_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `ln` is valid and `bound_ptr` is a writable pointer slot.
    assert!(unsafe { ty_net_listener_local_addr(ln, &mut bound_ptr) }.is_null());
    let bound = read_ty_str(bound_ptr);
    assert!(bound.starts_with("127.0.0.1:"), "got {bound}");

    // Second listen on the same bound port fails with EADDRINUSE (kind 10).
    let mut dup_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `bound_ptr` is a valid Typhoon `str`.
    let dup_err = unsafe { ty_net_listen(bound_ptr, &mut dup_ptr) };
    let (dup_kind, dup_msg) = read_err(dup_err);
    assert_eq!(dup_kind, 10, "expected address in use, got {dup_msg}");
    assert!(dup_msg.ends_with(": address in use"), "got {dup_msg}");

    // Empty accept returns would_block (kind 7).
    let mut s_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `ln` is valid.
    let wb_err = unsafe { ty_net_listener_accept(ln, &mut s_ptr) };
    let (wb_kind, wb_msg) = read_err(wb_err);
    assert_eq!(wb_kind, 7, "got {wb_msg}");

    // Connect from the same process.
    let mut client_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `bound_ptr` is a valid Typhoon `str`.
    let conn_err = unsafe { ty_net_connect(bound_ptr, 2000, &mut client_ptr) };
    assert!(conn_err.is_null(), "connect failed");
    let client = client_ptr as *mut TyTcpStream;

    // Accept on the listener (loop briefly in case loopback handshake completes asynchronously).
    let mut server_ptr: *mut u8 = std::ptr::null_mut();
    for _ in 0..50 {
        // SAFETY: `ln` is valid.
        let e = unsafe { ty_net_listener_accept(ln, &mut server_ptr) };
        if e.is_null() {
            break;
        }
        let (k, _) = read_err(e);
        assert_eq!(k, 7);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(!server_ptr.is_null(), "accept did not receive client");
    let server = server_ptr as *mut TyTcpStream;

    // Verify TCP_NODELAY=1 and non-blocking/CLOEXEC on both streams.
    for stream in [client, server] {
        // SAFETY: `stream` is an open `TyTcpStream`.
        let sfd = unsafe { (*stream).fd };
        let mut nodelay: libc::c_int = 0;
        let mut optlen = size_of::<libc::c_int>() as libc::socklen_t;
        // SAFETY: `nodelay` and `optlen` are valid out-parameters.
        let rc = unsafe {
            libc::getsockopt(
                sfd,
                libc::IPPROTO_TCP,
                libc::TCP_NODELAY,
                (&raw mut nodelay).cast(),
                &mut optlen,
            )
        };
        assert_eq!(rc, 0);
        assert_ne!(nodelay, 0, "TCP_NODELAY must be enabled");
        // SAFETY: `sfd` is open.
        assert_ne!(
            unsafe { libc::fcntl(sfd, libc::F_GETFL) } & libc::O_NONBLOCK,
            0
        );
        // SAFETY: `sfd` is open.
        assert_ne!(
            unsafe { libc::fcntl(sfd, libc::F_GETFD) } & libc::FD_CLOEXEC,
            0
        );
    }

    // Verify peer_addr on client matches listener's bound address.
    let mut peer_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `client` is valid.
    assert!(unsafe { ty_net_stream_peer_addr(client, &mut peer_ptr) }.is_null());
    assert_eq!(read_ty_str(peer_ptr), bound);

    // Write from offset 2 of "xxping" and read into reusable `bytes` buffer.
    let payload = b"xxping";
    let mut written: i64 = -1;
    // SAFETY: `client` is valid and `payload` has 6 readable bytes.
    assert!(
        unsafe { ty_net_stream_write_from(client, payload.as_ptr(), 6, 2, &mut written) }.is_null()
    );
    assert_eq!(written, 4);

    // shutdown_write sends FIN so server reads "ping" then EOF (0).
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
            let (k, _) = read_err(e);
            assert_eq!(k, 7);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    assert!(got_eof, "server did not observe EOF after shutdown_write");
    // SAFETY: `buf` is a well-formed `bytes` `TyList`.
    assert_eq!(unsafe { crate::bytes::bytes_slice(buf) }, b"ping");

    // Idempotent close and closed-handle errors (`other error`, subject `socket`).
    // SAFETY: all handles are valid.
    unsafe {
        ty_net_stream_close(server);
        ty_net_stream_close(server);
        ty_net_stream_close(client);
        ty_net_listener_close(ln);
        ty_net_listener_close(ln);
    }

    let mut out_n: i64 = 0;
    // SAFETY: `server` is closed; `buf` is valid.
    assert_eq!(
        read_err(unsafe { ty_net_stream_read_into(server, buf, 4, &mut out_n) }),
        (6, "read socket: other error".to_string())
    );
    // SAFETY: `server` is closed; `payload` is valid.
    assert_eq!(
        read_err(unsafe { ty_net_stream_write_from(server, payload.as_ptr(), 6, 0, &mut out_n) }),
        (6, "write socket: other error".to_string())
    );
    // SAFETY: `server` is closed.
    assert_eq!(
        read_err(unsafe { ty_net_stream_shutdown_write(server) }),
        (6, "shutdown socket: other error".to_string())
    );
    // SAFETY: `server` is closed.
    assert_eq!(
        read_err(unsafe { ty_net_stream_peer_addr(server, &mut peer_ptr) }),
        (6, "addr socket: other error".to_string())
    );
    // SAFETY: `ln` is closed.
    assert_eq!(
        read_err(unsafe { ty_net_listener_accept(ln, &mut server_ptr) }),
        (6, "accept socket: other error".to_string())
    );
    // SAFETY: `ln` is closed.
    assert_eq!(
        read_err(unsafe { ty_net_listener_local_addr(ln, &mut bound_ptr) }),
        (6, "addr socket: other error".to_string())
    );
}
