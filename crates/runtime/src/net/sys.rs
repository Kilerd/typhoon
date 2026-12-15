//! Low-level POSIX socket, address, and error helpers for `std.net`
//! (RFC-0013 §4.5, §4.7).

use std::net::SocketAddr;

use crate::io::TyIoError;
use crate::ty_panic;

#[cfg(unix)]
use std::ffi::c_int;
#[cfg(unix)]
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddrV4, SocketAddrV6};
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

/// Listen backlog passed to `listen(2)` (RFC-0013 §4.7 #2).
#[cfg(unix)]
pub(super) const LISTEN_BACKLOG: c_int = 128;

// ---------------------------------------------------------------------------
// Error kinds (RFC-0013 §4.5 #2, strictly scoped to `std.net`)
// ---------------------------------------------------------------------------

/// `IoError` numeric kinds produced by `std.net` (RFC-0013 §4.5 #2).
///
/// Kinds `7..=13` are produced exclusively by `std.net`; `std.fs` and `std.io`
/// keep `IoErrKind` (`1..=6`) unchanged.
#[repr(i64)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NetErrKind {
    /// `1`: unregistered or closed token in `Poller.modify`.
    NotFound = 1,
    /// `2`: `EACCES`, `EPERM`.
    PermissionDenied = 2,
    /// `6`: other OS error, closed handle, `EMFILE`/`ENFILE`/`ENOBUFS`/`ENOMEM`.
    Other = 6,
    /// `7`: `EAGAIN`, `EWOULDBLOCK`.
    WouldBlock = 7,
    /// `8`: `ECONNRESET`, `ECONNABORTED`.
    ConnectionReset = 8,
    /// `9`: `EPIPE`.
    BrokenPipe = 9,
    /// `10`: `EADDRINUSE`.
    AddressInUse = 10,
    /// `11`: `ECONNREFUSED`.
    ConnectionRefused = 11,
    /// `12`: malformed literal `ip:port` (pre-syscall).
    InvalidAddress = 12,
    /// `13`: `ETIMEDOUT` or `net.connect` deadline expiry.
    TimedOut = 13,
}

impl NetErrKind {
    /// Fixed English `<reason>` text from RFC-0013 §4.5 #2.
    pub(crate) fn reason(self) -> &'static str {
        match self {
            NetErrKind::NotFound => "not found",
            NetErrKind::PermissionDenied => "permission denied",
            NetErrKind::Other => "other error",
            NetErrKind::WouldBlock => "would block",
            NetErrKind::ConnectionReset => "connection reset",
            NetErrKind::BrokenPipe => "broken pipe",
            NetErrKind::AddressInUse => "address in use",
            NetErrKind::ConnectionRefused => "connection refused",
            NetErrKind::InvalidAddress => "invalid address",
            NetErrKind::TimedOut => "timed out",
        }
    }
}

/// Maps a POSIX `errno` to a `std.net` [`NetErrKind`] (RFC-0013 §4.5 #2).
#[cfg(unix)]
pub(crate) fn net_err_kind(errno: c_int) -> NetErrKind {
    match errno {
        libc::EACCES | libc::EPERM => NetErrKind::PermissionDenied,
        e if e == libc::EAGAIN || e == libc::EWOULDBLOCK => NetErrKind::WouldBlock,
        libc::ECONNRESET | libc::ECONNABORTED => NetErrKind::ConnectionReset,
        libc::EPIPE => NetErrKind::BrokenPipe,
        libc::EADDRINUSE => NetErrKind::AddressInUse,
        libc::ECONNREFUSED => NetErrKind::ConnectionRefused,
        libc::ETIMEDOUT => NetErrKind::TimedOut,
        _ => NetErrKind::Other,
    }
}

/// Maps a POSIX `errno` from `connect(2)` to a `std.net` [`NetErrKind`]:
/// `EAGAIN`/`EWOULDBLOCK` (e.g., routing cache exhaustion on Linux) maps to
/// `Other` because `net.connect` does not produce `would block` (RFC-0013 §4.1).
#[cfg(unix)]
pub(crate) fn connect_err_kind(errno: c_int) -> NetErrKind {
    match net_err_kind(errno) {
        NetErrKind::WouldBlock => NetErrKind::Other,
        other => other,
    }
}

/// Maps a post-`accept` socket configuration error (`fcntl`/`setsockopt`) so
/// queued peer-RST sockets on macOS (`EINVAL`/`ECONNRESET`) are absorbed by
/// [`accept_loop_with`] (RFC-0013 §4.5 #3).
#[cfg(all(unix, any(not(target_os = "linux"), test)))]
pub(crate) fn map_post_accept_errno(errno: c_int) -> c_int {
    if errno == libc::EINVAL || errno == libc::ECONNRESET {
        libc::ECONNABORTED
    } else {
        errno
    }
}

/// Allocates a `TyIoError` formatted as `<verb> <subject>: <reason>`
/// (RFC-0010 §4.11, RFC-0013 §4.5 #2).
pub(crate) fn net_error(verb: &str, kind: NetErrKind, subject: &[u8]) -> *mut TyIoError {
    crate::io::io_error_from_parts(verb, kind as i64, kind.reason(), subject)
}

/// Panics with a static ASCII message via [`ty_panic`].
pub(super) fn panic_static(msg: &'static [u8]) -> ! {
    // SAFETY: `msg` is a static byte slice of `msg.len()` readable bytes.
    unsafe { ty_panic(msg.as_ptr(), msg.len()) }
}

// ---------------------------------------------------------------------------
// Literal address parsing and POSIX `sockaddr` conversion (RFC-0013 §4.7)
// ---------------------------------------------------------------------------

/// Parses a literal `"ip:port"` or `"[ipv6]:port"` byte slice without DNS
/// (RFC-0013 §4.7 #1).
pub(crate) fn parse_socket_addr(raw: &[u8]) -> Option<SocketAddr> {
    let text = std::str::from_utf8(raw).ok()?;
    text.parse::<SocketAddr>().ok()
}

/// Converts a [`SocketAddr`] into a POSIX `(sockaddr_storage, socklen_t)` pair.
#[cfg(unix)]
pub(crate) fn addr_to_sockaddr(addr: SocketAddr) -> (libc::sockaddr_storage, libc::socklen_t) {
    // SAFETY: An all-zero byte pattern is a valid representation of `libc::sockaddr_storage`.
    let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
    match addr {
        SocketAddr::V4(v4) => {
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
            let len = size_of::<libc::sockaddr_in>();
            // SAFETY: `sockaddr_storage` is larger than and aligned for `sockaddr_in`.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    (&raw const sa).cast::<u8>(),
                    (&raw mut storage).cast::<u8>(),
                    len,
                );
            }
            (storage, len as libc::socklen_t)
        }
        SocketAddr::V6(v6) => {
            // SAFETY: An all-zero byte pattern is a valid representation of `libc::sockaddr_in6`.
            let mut sa: libc::sockaddr_in6 = unsafe { std::mem::zeroed() };
            #[cfg(target_os = "macos")]
            {
                sa.sin6_len = size_of::<libc::sockaddr_in6>() as u8;
            }
            sa.sin6_family = libc::AF_INET6 as libc::sa_family_t;
            sa.sin6_port = v6.port().to_be();
            sa.sin6_flowinfo = v6.flowinfo();
            sa.sin6_addr = libc::in6_addr {
                s6_addr: v6.ip().octets(),
            };
            sa.sin6_scope_id = v6.scope_id();
            let len = size_of::<libc::sockaddr_in6>();
            // SAFETY: `sockaddr_storage` is larger than and aligned for `sockaddr_in6`.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    (&raw const sa).cast::<u8>(),
                    (&raw mut storage).cast::<u8>(),
                    len,
                );
            }
            (storage, len as libc::socklen_t)
        }
    }
}

/// Decodes a POSIX `(sockaddr_storage, socklen_t)` back into a [`SocketAddr`].
#[cfg(unix)]
pub(crate) fn sockaddr_to_addr(
    storage: &libc::sockaddr_storage,
    len: libc::socklen_t,
) -> Option<SocketAddr> {
    let family = c_int::from(storage.ss_family);
    let len = len as usize;
    if family == libc::AF_INET {
        if len < size_of::<libc::sockaddr_in>() {
            return None;
        }
        // SAFETY: `len >= size_of::<sockaddr_in>()` and `storage` holds an `AF_INET` address.
        let sa = unsafe {
            std::ptr::read_unaligned(
                (storage as *const libc::sockaddr_storage).cast::<libc::sockaddr_in>(),
            )
        };
        let ip = Ipv4Addr::from(sa.sin_addr.s_addr.to_ne_bytes());
        let port = u16::from_be(sa.sin_port);
        Some(SocketAddr::V4(SocketAddrV4::new(ip, port)))
    } else if family == libc::AF_INET6 {
        if len < size_of::<libc::sockaddr_in6>() {
            return None;
        }
        // SAFETY: `len >= size_of::<sockaddr_in6>()` and `storage` holds an `AF_INET6` address.
        let sa = unsafe {
            std::ptr::read_unaligned(
                (storage as *const libc::sockaddr_storage).cast::<libc::sockaddr_in6>(),
            )
        };
        let ip = Ipv6Addr::from(sa.sin6_addr.s6_addr);
        let port = u16::from_be(sa.sin6_port);
        Some(SocketAddr::V6(SocketAddrV6::new(
            ip,
            port,
            sa.sin6_flowinfo,
            sa.sin6_scope_id,
        )))
    } else {
        None
    }
}

// ---------------------------------------------------------------------------
// POSIX socket helpers (RFC-0013 §4.5, §4.7)
// ---------------------------------------------------------------------------

/// Sets an integer socket option via `setsockopt(2)`.
#[cfg(unix)]
pub(super) fn set_sockopt_int(
    fd: c_int,
    level: c_int,
    optname: c_int,
    val: c_int,
) -> Result<(), c_int> {
    // SAFETY: `&val` points to `size_of::<c_int>()` readable bytes.
    let rc = unsafe {
        libc::setsockopt(
            fd,
            level,
            optname,
            (&raw const val).cast(),
            size_of::<c_int>() as libc::socklen_t,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(crate::errno::get())
    }
}

/// Sets `FD_CLOEXEC` and `O_NONBLOCK` on an open socket descriptor (non-Linux
/// Unix, where `socket`/`accept` lack atomic `SOCK_NONBLOCK | SOCK_CLOEXEC`).
#[cfg(all(unix, not(target_os = "linux")))]
pub(super) fn set_nonblock_cloexec(fd: c_int) -> Result<(), c_int> {
    // SAFETY: `fd` is an open descriptor; `F_SETFD` takes an `int` flag.
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(crate::errno::get());
    }
    // SAFETY: `fd` is an open descriptor; `F_GETFL` takes no extra args.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(crate::errno::get());
    }
    // SAFETY: `fd` is an open descriptor and `flags` came from `F_GETFL`.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(crate::errno::get());
    }
    Ok(())
}

/// Sets per-socket `SO_NOSIGPIPE=1` on macOS as defense-in-depth over `SIG_IGN`
/// (RFC-0013 §4.5 #4).
#[cfg(target_os = "macos")]
pub(super) fn set_nosigpipe(fd: c_int) -> Result<(), c_int> {
    set_sockopt_int(fd, libc::SOL_SOCKET, libc::SO_NOSIGPIPE, 1)
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(super) fn set_nosigpipe(_fd: c_int) -> Result<(), c_int> {
    Ok(())
}

/// Opens a new non-blocking, close-on-exec TCP socket for `addr`'s address family.
#[cfg(unix)]
pub(super) fn create_tcp_socket(addr: SocketAddr) -> Result<OwnedFd, c_int> {
    let domain = match addr {
        SocketAddr::V4(_) => libc::AF_INET,
        SocketAddr::V6(_) => libc::AF_INET6,
    };
    #[cfg(target_os = "linux")]
    let sock_type = libc::SOCK_STREAM | libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let sock_type = libc::SOCK_STREAM;

    // SAFETY: `socket(2)` takes integer constants and has no pointer preconditions.
    let raw = unsafe { libc::socket(domain, sock_type, 0) };
    if raw < 0 {
        return Err(crate::errno::get());
    }
    // SAFETY: `raw >= 0` is a newly created open socket descriptor owned exclusively here.
    let fd = unsafe { OwnedFd::from_raw_fd(raw) };
    #[cfg(not(target_os = "linux"))]
    set_nonblock_cloexec(fd.as_raw_fd())?;
    set_nosigpipe(fd.as_raw_fd())?;
    Ok(fd)
}

/// Whether an `accept(2)` error is a transient/peer abort that should be
/// discarded inside the runtime loop (RFC-0013 §4.5 #3).
#[cfg(unix)]
pub(crate) fn is_transient_accept_errno(errno: c_int) -> bool {
    let common = errno == libc::EINTR || errno == libc::ECONNABORTED;
    #[cfg(target_os = "linux")]
    let platform = matches!(
        errno,
        libc::ENETDOWN
            | libc::EPROTO
            | libc::ENOPROTOOPT
            | libc::EHOSTDOWN
            | libc::ENONET
            | libc::EHOSTUNREACH
            | libc::EOPNOTSUPP
            | libc::ENETUNREACH
    );
    #[cfg(not(target_os = "linux"))]
    let platform = false;
    common || platform
}

/// Runs an accept loop with injectable `try_accept` for unit testing
/// (RFC-0013 §4.5 #3, §4.11 #3).
#[cfg(unix)]
pub(crate) fn accept_loop_with<T, F>(mut try_accept: F) -> Result<T, NetErrKind>
where
    F: FnMut() -> Result<T, c_int>,
{
    loop {
        match try_accept() {
            Ok(accepted) => return Ok(accepted),
            Err(errno) if is_transient_accept_errno(errno) => continue,
            Err(errno) => return Err(net_err_kind(errno)),
        }
    }
}

/// Retries a single non-blocking `read`/`write` syscall on `EINTR` only
/// (RFC-0013 §4.5 #3, §4.11 #3).
#[cfg(unix)]
pub(crate) fn retry_eintr_with<T, F>(mut op: F) -> Result<T, NetErrKind>
where
    F: FnMut() -> Result<T, c_int>,
{
    loop {
        match op() {
            Ok(val) => return Ok(val),
            Err(errno) if errno == libc::EINTR => continue,
            Err(errno) => return Err(net_err_kind(errno)),
        }
    }
}

/// Monotonic deadline in nanoseconds backed by [`crate::time::ty_time_ns`],
/// avoiding `std::time::Instant` / `u128` division in the native runtime.
#[cfg(unix)]
#[derive(Clone, Copy)]
pub(super) struct MonotonicDeadline(Option<i64>);

#[cfg(unix)]
impl MonotonicDeadline {
    /// Creates a deadline `timeout_ms` milliseconds from now (`None` when
    /// converting or adding `timeout_ms` overflows `i64` nanoseconds).
    #[inline]
    pub(super) fn after_ms(timeout_ms: i64) -> Self {
        let deadline = timeout_ms
            .checked_mul(1_000_000)
            .and_then(|ns| crate::time::ty_time_ns(1).checked_add(ns));
        Self(deadline)
    }

    /// Remaining wait time in milliseconds clamped to `1..=c_int::MAX`, or
    /// `None` once the deadline has elapsed.
    #[inline]
    pub(super) fn remaining_poll_ms(self) -> Option<c_int> {
        let Some(dl) = self.0 else {
            return Some(c_int::MAX);
        };
        let rem_ns = dl.saturating_sub(crate::time::ty_time_ns(1));
        if rem_ns <= 0 {
            return None;
        }
        let ms = (rem_ns / 1_000_000).clamp(1, i64::from(c_int::MAX));
        Some(ms as c_int)
    }
}

/// Waits for an in-progress non-blocking `connect(2)` to finish within
/// `timeout_ms` (negative = infinite, `0` = immediate poll), then checks
/// `SO_ERROR` via `get_so_error` (RFC-0013 §4.5 #3, §4.7 #3).
#[cfg(unix)]
pub(crate) fn poll_connect_with<P, E>(
    timeout_ms: i64,
    mut poll_once: P,
    mut get_so_error: E,
) -> Result<(), NetErrKind>
where
    P: FnMut(c_int) -> Result<c_int, c_int>,
    E: FnMut() -> Result<c_int, c_int>,
{
    let deadline = if timeout_ms > 0 {
        MonotonicDeadline::after_ms(timeout_ms)
    } else {
        MonotonicDeadline(None)
    };

    loop {
        let wait_ms: c_int = if timeout_ms < 0 {
            -1
        } else if timeout_ms == 0 {
            0
        } else {
            match deadline.remaining_poll_ms() {
                Some(ms) => ms,
                None => return Err(NetErrKind::TimedOut),
            }
        };

        match poll_once(wait_ms) {
            Ok(n) if n > 0 => {
                let so_err = get_so_error().map_err(connect_err_kind)?;
                return if so_err == 0 {
                    Ok(())
                } else {
                    Err(connect_err_kind(so_err))
                };
            }
            Ok(_) => {
                if timeout_ms == 0 {
                    return Err(NetErrKind::TimedOut);
                }
            }
            Err(errno) if errno == libc::EINTR => continue,
            Err(errno) => return Err(connect_err_kind(errno)),
        }
    }
}

/// Real `poll(POLLOUT)` + `getsockopt(SO_ERROR)` wait for `net.connect`.
#[cfg(unix)]
pub(super) fn wait_connect_ready(fd: c_int, timeout_ms: i64) -> Result<(), NetErrKind> {
    poll_connect_with(
        timeout_ms,
        |wait_ms| {
            let mut pfd = libc::pollfd {
                fd,
                events: libc::POLLOUT,
                revents: 0,
            };
            // SAFETY: `pfd` is one valid `pollfd` live for the duration of `poll(2)`.
            let rc = unsafe { libc::poll(&mut pfd, 1, wait_ms) };
            if rc >= 0 {
                Ok(rc)
            } else {
                Err(crate::errno::get())
            }
        },
        || {
            let mut so_err: c_int = 0;
            let mut optlen = size_of::<c_int>() as libc::socklen_t;
            // SAFETY: `so_err` and `optlen` are valid writable out-parameters.
            let rc = unsafe {
                libc::getsockopt(
                    fd,
                    libc::SOL_SOCKET,
                    libc::SO_ERROR,
                    (&raw mut so_err).cast(),
                    &mut optlen,
                )
            };
            if rc == 0 {
                Ok(so_err)
            } else {
                Err(crate::errno::get())
            }
        },
    )
}

/// Issues a single non-blocking TCP write on `fd` (RFC-0013 §4.4 #2, §4.5 #4).
///
/// # Safety
///
/// `ptr` must point to at least `count` readable bytes.
#[cfg(unix)]
pub(super) unsafe fn raw_socket_write(fd: c_int, ptr: *const u8, count: usize) -> isize {
    #[cfg(target_os = "linux")]
    // SAFETY: Caller guarantees `ptr` has `count` readable bytes.
    unsafe {
        libc::send(fd, ptr.cast(), count, libc::MSG_NOSIGNAL)
    }
    #[cfg(not(target_os = "linux"))]
    // SAFETY: Caller guarantees `ptr` has `count` readable bytes; `SO_NOSIGPIPE`
    // and `SIG_IGN` suppress `SIGPIPE`.
    unsafe {
        libc::write(fd, ptr.cast(), count)
    }
}
