//! Non-blocking TCP networking runtime (`std.net`, native only, RFC-0013).
//!
//! Provides the `ty_net_*` C-ABI entry points for `TcpListener` and `TcpStream`
//! using POSIX sockets via the workspace's existing `libc` dependency (zero new
//! crates, zero wasm code). Every socket is configured non-blocking and
//! close-on-exec before returning to Typhoon code, and `close()` is explicit
//! and idempotent with no GC finalizers.

mod poller;
mod sys;

#[cfg(unix)]
use std::net::SocketAddr;
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd};

use crate::io::{TyIoError, succeed};
use crate::str_build::str_from_utf8_lossy;
use crate::{TyList, out_of_memory, str_bytes, ty_alloc, ty_list_grow};

use sys::{NetErrKind, net_error, panic_static, parse_socket_addr};

#[cfg(unix)]
use sys::{
    LISTEN_BACKLOG, accept_loop_with, addr_to_sockaddr, connect_err_kind, create_tcp_socket,
    net_err_kind, raw_socket_write, retry_eintr_with, set_sockopt_int, sockaddr_to_addr,
    wait_connect_ready,
};
#[cfg(all(unix, not(target_os = "linux")))]
use sys::{map_post_accept_errno, set_nonblock_cloexec, set_nosigpipe};

// RFC-0013 §4.9 #1: `IoError.would_block()` loads `TyIoError.kind` inline at
// byte offset 0 on both native and wasm targets.
const _: () = assert!(std::mem::offset_of!(TyIoError, kind) == 0);

// ---------------------------------------------------------------------------
// Opaque runtime handle layouts (RFC-0013 §4.2 #2)
// ---------------------------------------------------------------------------

/// Runtime layout of `std.net.TcpListener` (RFC-0013 §4.2 #2).
#[repr(C)]
pub struct TyTcpListener {
    /// Underlying socket descriptor, or `-1` once closed.
    pub(crate) fd: i32,
    /// Cached bound address `str` (traced GC pointer).
    pub(crate) local_addr: *mut u8,
}

/// Runtime layout of `std.net.TcpStream` (RFC-0013 §4.2 #2).
#[repr(C)]
pub struct TyTcpStream {
    /// Underlying socket descriptor, or `-1` once closed.
    pub(crate) fd: i32,
    /// Cached peer address `str` (traced GC pointer).
    pub(crate) peer_addr: *mut u8,
}

/// Allocates a [`TyTcpListener`] on the traced GC heap.
fn alloc_listener(fd: i32, local_addr: *mut u8) -> *mut TyTcpListener {
    let ptr = ty_alloc(size_of::<TyTcpListener>()) as *mut TyTcpListener;
    // SAFETY: `ty_alloc` returns a valid writable block of at least
    // `size_of::<TyTcpListener>()` bytes; `local_addr` stays live on the stack.
    unsafe {
        std::ptr::write(ptr, TyTcpListener { fd, local_addr });
    }
    ptr
}

/// Allocates a [`TyTcpStream`] on the traced GC heap.
fn alloc_stream(fd: i32, peer_addr: *mut u8) -> *mut TyTcpStream {
    let ptr = ty_alloc(size_of::<TyTcpStream>()) as *mut TyTcpStream;
    // SAFETY: `ty_alloc` returns a valid writable block of at least
    // `size_of::<TyTcpStream>()` bytes; `peer_addr` stays live on the stack.
    unsafe {
        std::ptr::write(ptr, TyTcpStream { fd, peer_addr });
    }
    ptr
}

// ---------------------------------------------------------------------------
// Public C-ABI runtime entry points (RFC-0013 §4.9 #2)
// ---------------------------------------------------------------------------

/// `std.net.listen(addr: str) -> Result<TcpListener, IoError>` (RFC-0013 §4.7).
///
/// # Safety
///
/// `addr` must point at a well-formed Typhoon `str` header and `out` at a
/// writable pointer slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_listen(addr: *const u8, out: *mut *mut u8) -> *mut TyIoError {
    // SAFETY: Caller guarantees `addr` is a valid Typhoon `str`.
    let addr_bytes = unsafe { str_bytes(addr) };
    let Some(parsed) = parse_socket_addr(addr_bytes) else {
        return net_error("listen", NetErrKind::InvalidAddress, addr_bytes);
    };
    #[cfg(unix)]
    {
        let fd = match create_tcp_socket(parsed) {
            Ok(fd) => fd,
            Err(errno) => return net_error("listen", net_err_kind(errno), addr_bytes),
        };
        let raw_fd = fd.as_raw_fd();
        if let Err(errno) = set_sockopt_int(raw_fd, libc::SOL_SOCKET, libc::SO_REUSEADDR, 1) {
            return net_error("listen", net_err_kind(errno), addr_bytes);
        }
        if matches!(parsed, SocketAddr::V6(_))
            && let Err(errno) = set_sockopt_int(raw_fd, libc::IPPROTO_IPV6, libc::IPV6_V6ONLY, 1)
        {
            return net_error("listen", net_err_kind(errno), addr_bytes);
        }
        let (storage, len) = addr_to_sockaddr(parsed);
        // SAFETY: `storage` holds a valid sockaddr of `len` bytes for `raw_fd`'s family.
        if unsafe { libc::bind(raw_fd, (&raw const storage).cast(), len) } < 0 {
            return net_error("listen", net_err_kind(crate::errno::get()), addr_bytes);
        }
        // SAFETY: `raw_fd` is a valid bound TCP socket.
        if unsafe { libc::listen(raw_fd, LISTEN_BACKLOG) } < 0 {
            return net_error("listen", net_err_kind(crate::errno::get()), addr_bytes);
        }
        // SAFETY: An all-zero byte pattern is a valid representation of `libc::sockaddr_storage`.
        let mut bound: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
        let mut bound_len = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
        // SAFETY: `bound` has space for `bound_len` bytes.
        if unsafe { libc::getsockname(raw_fd, (&raw mut bound).cast(), &mut bound_len) } < 0 {
            return net_error("listen", net_err_kind(crate::errno::get()), addr_bytes);
        }
        let formatted = sockaddr_to_addr(&bound, bound_len)
            .unwrap_or(parsed)
            .to_string();
        let local_addr = str_from_utf8_lossy(formatted.as_bytes());
        let listener = alloc_listener(fd.into_raw_fd(), local_addr);
        // SAFETY: Caller guarantees `out` is a writable pointer slot.
        unsafe { succeed(out, listener as *mut u8) }
    }
    #[cfg(not(unix))]
    {
        let _ = (parsed, out);
        net_error("listen", NetErrKind::Other, addr_bytes)
    }
}

/// `std.net.connect(addr: str, timeout_ms: int) -> Result<TcpStream, IoError>`
/// (RFC-0013 §4.7 #3).
///
/// # Safety
///
/// `addr` must point at a well-formed Typhoon `str` header and `out` at a
/// writable pointer slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_connect(
    addr: *const u8,
    timeout_ms: i64,
    out: *mut *mut u8,
) -> *mut TyIoError {
    // SAFETY: Caller guarantees `addr` is a valid Typhoon `str`.
    let addr_bytes = unsafe { str_bytes(addr) };
    let Some(parsed) = parse_socket_addr(addr_bytes) else {
        return net_error("connect", NetErrKind::InvalidAddress, addr_bytes);
    };
    #[cfg(unix)]
    {
        let fd = match create_tcp_socket(parsed) {
            Ok(fd) => fd,
            Err(errno) => return net_error("connect", connect_err_kind(errno), addr_bytes),
        };
        let raw_fd = fd.as_raw_fd();
        if let Err(errno) = set_sockopt_int(raw_fd, libc::IPPROTO_TCP, libc::TCP_NODELAY, 1) {
            return net_error("connect", connect_err_kind(errno), addr_bytes);
        }
        let (storage, len) = addr_to_sockaddr(parsed);
        // SAFETY: `storage` holds a valid sockaddr of `len` bytes for `raw_fd`'s family.
        let rc = unsafe { libc::connect(raw_fd, (&raw const storage).cast(), len) };
        if rc < 0 {
            let errno = crate::errno::get();
            if errno == libc::EINPROGRESS || errno == libc::EINTR {
                if let Err(kind) = wait_connect_ready(raw_fd, timeout_ms) {
                    return net_error("connect", kind, addr_bytes);
                }
            } else {
                return net_error("connect", connect_err_kind(errno), addr_bytes);
            }
        }
        let formatted = parsed.to_string();
        let peer_addr = str_from_utf8_lossy(formatted.as_bytes());
        let stream = alloc_stream(fd.into_raw_fd(), peer_addr);
        // SAFETY: Caller guarantees `out` is a writable pointer slot.
        unsafe { succeed(out, stream as *mut u8) }
    }
    #[cfg(not(unix))]
    {
        let _ = (parsed, timeout_ms, out);
        net_error("connect", NetErrKind::Other, addr_bytes)
    }
}

/// `TcpListener.accept(self) -> Result<TcpStream, IoError>` (RFC-0013 §4.5 #3).
///
/// # Safety
///
/// `ln` must point at a valid [`TyTcpListener`] and `out` at a writable pointer slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_listener_accept(
    ln: *mut TyTcpListener,
    out: *mut *mut u8,
) -> *mut TyIoError {
    // SAFETY: Caller guarantees `ln` is a valid `TyTcpListener`.
    let fd = unsafe { (*ln).fd };
    if fd < 0 {
        return net_error("accept", NetErrKind::Other, b"socket");
    }
    #[cfg(unix)]
    {
        let accepted = accept_loop_with(|| {
            // SAFETY: An all-zero byte pattern is a valid representation of `libc::sockaddr_storage`.
            let mut storage: libc::sockaddr_storage = unsafe { std::mem::zeroed() };
            let mut len = size_of::<libc::sockaddr_storage>() as libc::socklen_t;
            #[cfg(target_os = "linux")]
            // SAFETY: `fd` is a listening socket; `storage` has `len` writable bytes.
            let raw = unsafe {
                libc::accept4(
                    fd,
                    (&raw mut storage).cast(),
                    &mut len,
                    libc::SOCK_NONBLOCK | libc::SOCK_CLOEXEC,
                )
            };
            #[cfg(not(target_os = "linux"))]
            // SAFETY: `fd` is a listening socket; `storage` has `len` writable bytes.
            let raw = unsafe { libc::accept(fd, (&raw mut storage).cast(), &mut len) };
            if raw < 0 {
                return Err(crate::errno::get());
            }
            // SAFETY: `raw >= 0` is a newly accepted socket descriptor owned exclusively here.
            let client = unsafe { OwnedFd::from_raw_fd(raw) };
            #[cfg(not(target_os = "linux"))]
            if let Err(errno) = set_nonblock_cloexec(client.as_raw_fd())
                .and_then(|()| set_nosigpipe(client.as_raw_fd()))
            {
                return Err(map_post_accept_errno(errno));
            }
            Ok((client, storage, len))
        });
        let (client, storage, len) = match accepted {
            Ok(v) => v,
            Err(kind) => {
                // SAFETY: `(*ln).local_addr` is a valid GC `str` stored when `ln` was created.
                let subject = unsafe { str_bytes((*ln).local_addr) };
                return net_error("accept", kind, subject);
            }
        };
        // RFC-0013 §4.7 #2: set `TCP_NODELAY=1` explicitly on every accepted stream.
        // Ignore peer-reset races (`EINVAL`/`ECONNRESET`) so the caller sees reset on I/O.
        let _ = set_sockopt_int(client.as_raw_fd(), libc::IPPROTO_TCP, libc::TCP_NODELAY, 1);
        let formatted = sockaddr_to_addr(&storage, len)
            .map(|a| a.to_string())
            .unwrap_or_default();
        let peer_addr = str_from_utf8_lossy(formatted.as_bytes());
        let stream = alloc_stream(client.into_raw_fd(), peer_addr);
        // SAFETY: Caller guarantees `out` is a writable pointer slot.
        unsafe { succeed(out, stream as *mut u8) }
    }
    #[cfg(not(unix))]
    {
        let _ = out;
        net_error("accept", NetErrKind::Other, b"socket")
    }
}

/// `TcpListener.local_addr(self) -> Result<str, IoError>` (RFC-0013 §4.7 #4).
///
/// # Safety
///
/// `ln` must point at a valid [`TyTcpListener`] and `out` at a writable pointer slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_listener_local_addr(
    ln: *const TyTcpListener,
    out: *mut *mut u8,
) -> *mut TyIoError {
    // SAFETY: Caller guarantees `ln` is a valid `TyTcpListener`.
    if unsafe { (*ln).fd } < 0 {
        return net_error("addr", NetErrKind::Other, b"socket");
    }
    // SAFETY: `(*ln).local_addr` is a valid `str` and `out` is a writable pointer slot.
    unsafe { succeed(out, (*ln).local_addr) }
}

/// `TcpListener.close(self)` (RFC-0013 §4.2 #3).
///
/// # Safety
///
/// `ln` must point at a valid [`TyTcpListener`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_listener_close(ln: *mut TyTcpListener) {
    // SAFETY: Caller guarantees `ln` is a valid `TyTcpListener`.
    let fd = unsafe { (*ln).fd };
    if fd < 0 {
        return;
    }
    // SAFETY: `ln` is exclusively accessed on the program's single thread.
    unsafe { (*ln).fd = -1 };
    #[cfg(unix)]
    // SAFETY: `fd` was owned by `ln`, invalidated above, and closed once without retrying `EINTR`.
    unsafe {
        libc::close(fd);
    }
}

/// `TcpStream.read_into(self, buf: bytes, max: int) -> Result<int, IoError>`
/// (RFC-0013 §4.4 #1).
///
/// # Safety
///
/// `s` must point at a valid [`TyTcpStream`], `buf` at a well-formed `bytes`
/// [`TyList`], and `out` at a writable `i64` slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_stream_read_into(
    s: *const TyTcpStream,
    buf: *mut TyList,
    max: i64,
    out: *mut i64,
) -> *mut TyIoError {
    if max <= 0 {
        panic_static(b"read_into max must be positive");
    }
    // SAFETY: Caller guarantees `s` is a valid `TyTcpStream`.
    let fd = unsafe { (*s).fd };
    if fd < 0 {
        return net_error("read", NetErrKind::Other, b"socket");
    }
    // SAFETY: Caller guarantees `buf` is a well-formed `bytes` `TyList`.
    let len = unsafe { (*buf).len.max(0) };
    let Some(needed) = len.checked_add(max) else {
        out_of_memory()
    };
    // SAFETY: `buf` is a well-formed `bytes` `TyList` (`elem_size = 1, atomic = 1`).
    unsafe { ty_list_grow(buf, 1, 1, needed) };
    #[cfg(unix)]
    {
        let count = usize::try_from(max)
            .unwrap_or(usize::MAX)
            .min(i32::MAX as usize);
        // SAFETY: `ty_list_grow` ensured `cap >= len + max` and `data` is non-null.
        let dst = unsafe { (*buf).data.add(len as usize) };
        let res = retry_eintr_with(|| {
            // SAFETY: `dst` has at least `count` writable bytes and `fd` is open.
            let n = unsafe { libc::read(fd, dst.cast(), count) };
            if n >= 0 {
                Ok(n as i64)
            } else {
                Err(crate::errno::get())
            }
        });
        match res {
            Ok(n) => {
                if n > 0 {
                    // SAFETY: `n <= count <= max`, so `len + n <= needed <= (*buf).cap`.
                    unsafe { (*buf).len = len + n };
                }
                // SAFETY: Caller guarantees `out` is a writable `i64` slot.
                unsafe { out.write_unaligned(n) };
                std::ptr::null_mut()
            }
            Err(kind) => {
                // SAFETY: `(*s).peer_addr` is a valid GC `str`.
                let subject = unsafe { str_bytes((*s).peer_addr) };
                net_error("read", kind, subject)
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = out;
        net_error("read", NetErrKind::Other, b"socket")
    }
}

/// `TcpStream.write` (`start = 0`) and `TcpStream.write_from` (RFC-0013 §4.4 #2).
///
/// # Safety
///
/// `s` must point at a valid [`TyTcpStream`], `data` must point to `len`
/// readable bytes whenever `len > 0`, and `out` must point at a writable `i64`
/// slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_stream_write_from(
    s: *const TyTcpStream,
    data: *const u8,
    len: i64,
    start: i64,
    out: *mut i64,
) -> *mut TyIoError {
    let len = len.max(0);
    if start < 0 || start > len {
        panic_static(b"write_from start out of range");
    }
    // SAFETY: Caller guarantees `s` is a valid `TyTcpStream`.
    let fd = unsafe { (*s).fd };
    if fd < 0 {
        return net_error("write", NetErrKind::Other, b"socket");
    }
    if start == len {
        // SAFETY: Caller guarantees `out` is a writable `i64` slot.
        unsafe { out.write_unaligned(0) };
        return std::ptr::null_mut();
    }
    #[cfg(unix)]
    {
        let remaining = (len - start) as usize;
        let count = remaining.min(i32::MAX as usize);
        // SAFETY: `0 <= start < len`, so `data` is non-null with at least `len`
        // readable bytes and `data.add(start)` has at least `count` readable bytes.
        let ptr = unsafe { data.add(start as usize) };
        let res = retry_eintr_with(|| {
            // SAFETY: `ptr` has at least `count` readable bytes and `fd` is open.
            let n = unsafe { raw_socket_write(fd, ptr, count) };
            if n >= 0 {
                Ok(n as i64)
            } else {
                Err(crate::errno::get())
            }
        });
        match res {
            Ok(n) => {
                // SAFETY: Caller guarantees `out` is a writable `i64` slot.
                unsafe { out.write_unaligned(n) };
                std::ptr::null_mut()
            }
            Err(kind) => {
                // SAFETY: `(*s).peer_addr` is a valid GC `str`.
                let subject = unsafe { str_bytes((*s).peer_addr) };
                net_error("write", kind, subject)
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = (data, out);
        net_error("write", NetErrKind::Other, b"socket")
    }
}

/// `TcpStream.shutdown_write(self) -> Result<None, IoError>` (RFC-0013 §4.4 #4).
///
/// # Safety
///
/// `s` must point at a valid [`TyTcpStream`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_stream_shutdown_write(s: *const TyTcpStream) -> *mut TyIoError {
    // SAFETY: Caller guarantees `s` is a valid `TyTcpStream`.
    let fd = unsafe { (*s).fd };
    if fd < 0 {
        return net_error("shutdown", NetErrKind::Other, b"socket");
    }
    #[cfg(unix)]
    {
        // SAFETY: `fd` is an open socket descriptor.
        if unsafe { libc::shutdown(fd, libc::SHUT_WR) } == 0 {
            return std::ptr::null_mut();
        }
        let errno = crate::errno::get();
        // SAFETY: `(*s).peer_addr` is a valid GC `str`.
        let subject = unsafe { str_bytes((*s).peer_addr) };
        net_error("shutdown", net_err_kind(errno), subject)
    }
    #[cfg(not(unix))]
    {
        net_error("shutdown", NetErrKind::Other, b"socket")
    }
}

/// `TcpStream.peer_addr(self) -> Result<str, IoError>` (RFC-0013 §4.7 #4).
///
/// # Safety
///
/// `s` must point at a valid [`TyTcpStream`] and `out` at a writable pointer slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_stream_peer_addr(
    s: *const TyTcpStream,
    out: *mut *mut u8,
) -> *mut TyIoError {
    // SAFETY: Caller guarantees `s` is a valid `TyTcpStream`.
    if unsafe { (*s).fd } < 0 {
        return net_error("addr", NetErrKind::Other, b"socket");
    }
    // SAFETY: `(*s).peer_addr` is a valid `str` and `out` is a writable pointer slot.
    unsafe { succeed(out, (*s).peer_addr) }
}

/// `TcpStream.close(self)` (RFC-0013 §4.2 #3).
///
/// # Safety
///
/// `s` must point at a valid [`TyTcpStream`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_stream_close(s: *mut TyTcpStream) {
    // SAFETY: Caller guarantees `s` is a valid `TyTcpStream`.
    let fd = unsafe { (*s).fd };
    if fd < 0 {
        return;
    }
    // SAFETY: `s` is exclusively accessed on the program's single thread.
    unsafe { (*s).fd = -1 };
    #[cfg(unix)]
    // SAFETY: `fd` was owned by `s`, invalidated above, and closed once without retrying `EINTR`.
    unsafe {
        libc::close(fd);
    }
}

#[cfg(test)]
#[path = "net_tests.rs"]
mod tests;
