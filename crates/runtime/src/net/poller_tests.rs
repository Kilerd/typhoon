//! Unit tests for `std.net.Poller` and `std.net.PollEvent` (RFC-0013 §4.6, §4.11 #3).

use std::time::{Duration, Instant};

use super::*;
use crate::io::TyIoError;
use crate::net::{
    TyTcpListener, TyTcpStream, ty_net_connect, ty_net_listen, ty_net_listener_accept,
    ty_net_listener_close, ty_net_listener_local_addr, ty_net_stream_close,
    ty_net_stream_read_into, ty_net_stream_shutdown_write, ty_net_stream_write_from,
};
use crate::str_build::str_from_utf8_lossy;
use crate::{str_bytes, ty_list_new};

fn make_ty_str(s: &str) -> *mut u8 {
    str_from_utf8_lossy(s.as_bytes())
}

fn read_err(err: *mut TyIoError) -> (i64, String) {
    assert!(!err.is_null(), "expected non-null TyIoError");
    // SAFETY: `err` is a valid `TyIoError` returned by runtime.
    unsafe {
        let kind = (*err).kind;
        let msg = String::from_utf8_lossy(str_bytes((*err).message)).into_owned();
        (kind, msg)
    }
}

fn new_poller() -> *mut TyPoller {
    let mut out: *mut u8 = std::ptr::null_mut();
    // SAFETY: `out` is a valid writable slot.
    let err = unsafe { ty_net_poller_new(&mut out) };
    assert!(err.is_null());
    assert!(!out.is_null());
    out as *mut TyPoller
}

fn open_pair() -> (*mut TyTcpListener, *mut TyTcpStream, *mut TyTcpStream) {
    let addr = make_ty_str("127.0.0.1:0");
    let mut ln_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `addr` is a valid Typhoon `str`.
    assert!(unsafe { ty_net_listen(addr, &mut ln_ptr) }.is_null());
    let ln = ln_ptr as *mut TyTcpListener;

    let mut bound_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `ln` is valid.
    assert!(unsafe { ty_net_listener_local_addr(ln, &mut bound_ptr) }.is_null());

    let mut client_ptr: *mut u8 = std::ptr::null_mut();
    // SAFETY: `bound_ptr` is a valid Typhoon `str`.
    assert!(unsafe { ty_net_connect(bound_ptr, 2000, &mut client_ptr) }.is_null());
    let client = client_ptr as *mut TyTcpStream;

    let mut server_ptr: *mut u8 = std::ptr::null_mut();
    for _ in 0..200 {
        // SAFETY: `ln` is valid.
        let err = unsafe { ty_net_listener_accept(ln, &mut server_ptr) };
        if err.is_null() {
            return (ln, client, server_ptr as *mut TyTcpStream);
        }
        assert_eq!(read_err(err).0, 7, "unexpected accept error");
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("timed out accepting loopback pair");
}

fn collect_events(list: *mut TyList) -> Vec<(i64, bool, bool)> {
    // SAFETY: `list` is a valid `TyList` of `*mut TyPollEvent`.
    unsafe {
        let len = (*list).len as usize;
        let ptrs = (*list).data as *const *const TyPollEvent;
        (0..len)
            .map(|i| {
                let ev = *ptrs.add(i);
                (
                    ty_net_event_token(ev),
                    ty_net_event_is_readable(ev) != 0,
                    ty_net_event_is_writable(ev) != 0,
                )
            })
            .collect()
    }
}

fn wait_events(
    p: *mut TyPoller,
    timeout_ms: i64,
    wake_fd: Option<c_int>,
) -> Vec<(i64, bool, bool)> {
    let mut out: *mut u8 = std::ptr::null_mut();
    // SAFETY: `p` and `out` are valid.
    let err = unsafe { poller_wait_with_wake(p, timeout_ms, wake_fd, &mut out) };
    assert!(err.is_null(), "unexpected wait error: {:?}", read_err(err));
    collect_events(out as *mut TyList)
}

#[cfg(unix)]
#[test]
fn empty_poller_wait_zero_and_short_timeout_succeed() {
    let p = new_poller();
    // Exercises RFC-0013 §4.6 #3 / §7 #2(d): `poll(dummy, 0, timeout)` on Linux & macOS.
    assert!(wait_events(p, 0, None).is_empty());
    let t0 = Instant::now();
    assert!(wait_events(p, 10, None).is_empty());
    assert!(
        t0.elapsed() >= Duration::from_millis(5),
        "poll(dummy, 0, 10) returned too early: {:?}",
        t0.elapsed()
    );
    // SAFETY: `p` is valid.
    unsafe { ty_net_poller_close(p) };
    // Double close is idempotent.
    // SAFETY: `p` is valid.
    unsafe { ty_net_poller_close(p) };
}

#[cfg(unix)]
#[test]
fn poller_wait_timeout_above_i32_max_returns_immediately_when_ready() {
    let p = new_poller();
    let (ln, client, server) = open_pair();
    // SAFETY: handles are valid.
    unsafe {
        assert!(ty_net_poller_register(p, client, 42, 0, 1).is_null());
        let t0 = Instant::now();
        let evs = wait_events(p, i64::from(i32::MAX) + 1, None);
        assert!(
            t0.elapsed() < Duration::from_secs(1),
            "expected immediate return on ready socket, took {:?}",
            t0.elapsed()
        );
        assert!(
            evs.iter().any(|&(tok, _, w)| tok == 42 && w),
            "expected token 42 writable, got {evs:?}"
        );
        ty_net_poller_close(p);
        ty_net_stream_close(client);
        ty_net_stream_close(server);
        ty_net_listener_close(ln);
    }
}

#[cfg(unix)]
#[test]
fn register_duplicates_modify_and_closed_handle_pruning() {
    let p = new_poller();
    let (ln, client, server) = open_pair();

    // Register listener + stream.
    // SAFETY: handles are valid.
    unsafe {
        assert!(ty_net_poller_register_listener(p, ln, 1).is_null());
        assert!(ty_net_poller_register(p, client, 2, 1, 0).is_null());
        // Duplicate token rejected (kind 6).
        let dup_tok = ty_net_poller_register(p, server, 2, 1, 0);
        assert_eq!(read_err(dup_tok).0, 6);
        // Duplicate fd rejected (kind 6).
        let dup_fd = ty_net_poller_register(p, client, 99, 1, 0);
        assert_eq!(read_err(dup_fd).0, 6);
        // Modifying a listener token fails with kind 6 (`other error`).
        let mod_ln = ty_net_poller_modify(p, 1, 1, 1);
        assert_eq!(read_err(mod_ln).0, 6);
        // Modifying an absent token fails with kind 1 (`not found`).
        let mod_miss = ty_net_poller_modify(p, 404, 1, 0);
        let (kind, msg) = read_err(mod_miss);
        assert_eq!(kind, 1);
        assert!(msg.contains("not found"), "unexpected msg: {msg}");

        // Closing `client` auto-detaches it: `modify` reports `not found` and
        // token `2` can be reused for `server` immediately.
        ty_net_stream_close(client);
        assert_eq!(read_err(ty_net_poller_modify(p, 2, 1, 1)).0, 1);
        assert!(ty_net_poller_register(p, server, 2, 1, 0).is_null());
        // Registering an already-closed handle fails with kind 6.
        assert_eq!(read_err(ty_net_poller_register(p, client, 3, 1, 0)).0, 6);

        // Unregister is idempotent.
        ty_net_poller_unregister(p, 2);
        ty_net_poller_unregister(p, 2);
        ty_net_poller_unregister(p, 999);

        // `poller.close()` clears registrations without closing registered sockets.
        ty_net_poller_close(p);
        assert!(
            (*ln).fd >= 0 && (*server).fd >= 0,
            "poller.close must not close registered sockets"
        );
        // Closed poller rejects fallible operations with kind 6.
        assert_eq!(read_err(ty_net_poller_register_listener(p, ln, 1)).0, 6);
        assert_eq!(read_err(ty_net_poller_modify(p, 1, 1, 0)).0, 6);
        let mut out: *mut u8 = std::ptr::null_mut();
        assert_eq!(read_err(ty_net_poller_wait(p, 0, &mut out)).0, 6);
        ty_net_poller_unregister(p, 1);

        ty_net_stream_close(server);
        ty_net_listener_close(ln);
    }
}

#[cfg(unix)]
#[test]
fn poller_reports_read_write_and_folds_hangup() {
    let p = new_poller();
    let (ln, client, server) = open_pair();

    // SAFETY: handles are valid.
    unsafe {
        assert!(ty_net_poller_register(p, server, 10, 1, 0).is_null());
        assert!(ty_net_poller_register(p, client, 20, 1, 1).is_null());

        // Client socket is immediately writable.
        let evs = wait_events(p, 1000, None);
        assert!(
            evs.iter().any(|&(tok, _, w)| tok == 20 && w),
            "expected client writable, got {evs:?}"
        );

        // Modify client to read-only, write from client, expect server readable.
        assert!(ty_net_poller_modify(p, 20, 1, 0).is_null());
        let mut wrote: i64 = 0;
        assert!(ty_net_stream_write_from(client, b"hi".as_ptr(), 2, 0, &mut wrote).is_null());
        assert_eq!(wrote, 2);

        let evs = wait_events(p, 1000, None);
        assert!(
            evs.iter().any(|&(tok, r, _)| tok == 10 && r),
            "expected server readable, got {evs:?}"
        );

        // Drain server and half-close client so server sees EOF.
        let buf = ty_list_new(1, 1, 16);
        let mut n: i64 = 0;
        assert!(ty_net_stream_read_into(server, buf, 16, &mut n).is_null());
        assert_eq!(n, 2);
        assert!(ty_net_stream_shutdown_write(client).is_null());

        let evs = wait_events(p, 1000, None);
        assert!(
            evs.iter().any(|&(tok, r, _)| tok == 10 && r),
            "expected server readable on peer FIN, got {evs:?}"
        );
        assert!(ty_net_stream_read_into(server, buf, 16, &mut n).is_null());
        assert_eq!(n, 0, "expected EOF after peer shutdown_write");

        ty_net_poller_close(p);
        ty_net_stream_close(client);
        ty_net_stream_close(server);
        ty_net_listener_close(ln);
    }
}

#[cfg(unix)]
#[test]
fn poller_folds_rst_hangup_into_both_readable_and_writable() {
    let p = new_poller();
    let (ln, client, server) = open_pair();

    // SAFETY: handles are valid.
    unsafe {
        // Watch only readable (r=1, w=0), then trigger peer RST via SO_LINGER 0.
        assert!(ty_net_poller_register(p, server, 10, 1, 0).is_null());
        let linger = libc::linger {
            l_onoff: 1,
            l_linger: 0,
        };
        assert_eq!(
            libc::setsockopt(
                (*client).fd,
                libc::SOL_SOCKET,
                libc::SO_LINGER,
                (&raw const linger).cast(),
                size_of::<libc::linger>() as libc::socklen_t,
            ),
            0
        );
        ty_net_stream_close(client);

        // Poll until the RST arrives (POLLHUP/POLLERR): because POLLOUT was not
        // requested, `is_writable` can only be true via err_bits folding.
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_folded_rw = false;
        while Instant::now() < deadline {
            let evs = wait_events(p, 100, None);
            if evs.iter().any(|&(tok, r, w)| tok == 10 && r && w) {
                saw_folded_rw = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            saw_folded_rw,
            "expected (r=1, w=0) RST event to fold into both is_readable and is_writable"
        );

        // Also watch only writable (r=0, w=1): POLLIN is not requested, so
        // `is_readable` can only be true via err_bits folding.
        assert!(ty_net_poller_modify(p, 10, 0, 1).is_null());
        let evs = wait_events(p, 1000, None);
        assert!(
            evs.iter().any(|&(tok, r, w)| tok == 10 && r && w),
            "expected (r=0, w=1) RST event to fold into both is_readable and is_writable, got {evs:?}"
        );

        ty_net_poller_close(p);
        ty_net_stream_close(server);
        ty_net_listener_close(ln);
    }
}

#[cfg(unix)]
#[test]
fn wakeup_pipe_unblocks_wait_drains_and_preserves_level_triggered_socket() {
    let (rfd, wfd) = crate::signal::create_nonblocking_cloexec_pipe().expect("wake pipe");
    let p = new_poller();
    let (ln, client, server) = open_pair();

    // SAFETY: handles and pipe fds are valid.
    unsafe {
        assert!(ty_net_poller_register(p, server, 7, 1, 0).is_null());
        // Make server readable AND write a wake byte to the self-pipe.
        let mut wrote: i64 = 0;
        assert!(ty_net_stream_write_from(client, b"x".as_ptr(), 1, 0, &mut wrote).is_null());
        let b: u8 = 1;
        assert_eq!(libc::write(wfd, (&raw const b).cast(), 1), 1);

        // First wait sees wake pipe -> drains it and returns Ok([]).
        let first = wait_events(p, -1, Some(rfd));
        assert!(
            first.is_empty(),
            "wake pipe must return Ok([]), got {first:?}"
        );

        // Confirm pipe is completely drained (no spin).
        let mut probe: u8 = 0;
        assert_eq!(libc::read(rfd, (&raw mut probe).cast(), 1), -1);
        let errno = crate::errno::get();
        assert!(errno == libc::EAGAIN || errno == libc::EWOULDBLOCK);

        // Next wait still sees the level-triggered readable socket (zero lost events).
        let second = wait_events(p, 1000, Some(rfd));
        assert!(
            second.iter().any(|&(tok, r, _)| tok == 7 && r),
            "expected level-triggered server readable after wake drain, got {second:?}"
        );

        ty_net_poller_close(p);
        ty_net_stream_close(client);
        ty_net_stream_close(server);
        ty_net_listener_close(ln);
        libc::close(rfd);
        libc::close(wfd);
    }
}
