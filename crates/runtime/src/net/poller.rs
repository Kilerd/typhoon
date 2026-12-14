//! POSIX `poll(2)` event loop (`std.net.Poller` and `std.net.PollEvent`,
//! native only, RFC-0013 §4.2, §4.6).

#[cfg(unix)]
use std::ffi::c_int;
#[cfg(unix)]
use std::time::{Duration, Instant};

#[cfg(unix)]
use crate::blocking::{NFds, PollFd, poll};
use crate::io::{TyIoError, succeed};
use crate::{TyList, out_of_memory, ty_alloc, ty_alloc_atomic, ty_list_grow, ty_list_new};

#[cfg(unix)]
use super::sys::net_err_kind;
use super::sys::{NetErrKind, net_error};
use super::{TyTcpListener, TyTcpStream};

// Both handle structs keep `fd: i32` at offset 0.
const _: () = {
    assert!(std::mem::offset_of!(TyTcpListener, fd) == 0);
    assert!(std::mem::offset_of!(TyTcpStream, fd) == 0);
};

/// Runtime layout of `std.net.PollEvent` (RFC-0013 §4.2 #2).
#[repr(C)]
pub struct TyPollEvent {
    /// Caller-supplied registration token.
    pub(crate) token: i64,
    /// Non-zero when readable (including folded `POLLHUP`/`POLLERR`/`POLLNVAL`).
    pub(crate) readable: u8,
    /// Non-zero when writable (including folded `POLLHUP`/`POLLERR`/`POLLNVAL`).
    pub(crate) writable: u8,
}

/// One active slot stored inside [`TyPoller::entries`] (GC-traced `TyList`).
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct PollEntry {
    pub(crate) token: i64,
    pub(crate) events: i16,
    pub(crate) is_listener: u8,
    /// Traced pointer to a [`TyTcpListener`] or [`TyTcpStream`].
    pub(crate) handle: *mut u8,
}

impl PollEntry {
    /// Reads the live socket descriptor from the referenced handle (`-1` once closed).
    ///
    /// # Safety
    ///
    /// `self.handle` must point at a valid [`TyTcpListener`] when
    /// `self.is_listener != 0`, or a valid [`TyTcpStream`] otherwise.
    unsafe fn fd(self) -> i32 {
        if self.is_listener != 0 {
            // SAFETY: Caller guarantees `self.handle` is a valid `TyTcpListener`.
            unsafe { (*(self.handle as *const TyTcpListener)).fd }
        } else {
            // SAFETY: Caller guarantees `self.handle` is a valid `TyTcpStream`.
            unsafe { (*(self.handle as *const TyTcpStream)).fd }
        }
    }
}

/// Runtime layout of `std.net.Poller` (RFC-0013 §4.2 #2).
#[repr(C)]
pub struct TyPoller {
    /// Non-zero once `Poller.close()` has been called.
    pub(crate) closed: u8,
    /// Traced `TyList` (`atomic = 0`) of [`PollEntry`] records.
    pub(crate) entries: *mut TyList,
    /// Reusable `ty_alloc_atomic` scratch array of `PollFd`s for `poll(2)`.
    pub(crate) pollfds: *mut u8,
    /// Capacity of `pollfds` in `PollFd` elements.
    pub(crate) pollfds_cap: i64,
}

/// Builds a `poll(2)` interest mask from Typhoon booleans (RFC-0013 §4.6 #2).
#[cfg(unix)]
fn interest_mask(readable: u8, writable: u8) -> i16 {
    let r = if readable != 0 { libc::POLLIN } else { 0 };
    let w = if writable != 0 { libc::POLLOUT } else { 0 };
    r | w
}

/// Returns a mutable slice over the active [`PollEntry`] records in `entries`.
///
/// # Safety
///
/// `entries` must point at a well-formed `TyList` of [`PollEntry`] values.
unsafe fn entries_slice_mut<'a>(entries: *mut TyList) -> &'a mut [PollEntry] {
    // SAFETY: Caller guarantees `entries` is a valid `TyList` of `PollEntry`.
    let len = unsafe { (*entries).len.max(0) as usize };
    if len == 0 {
        return &mut [];
    }
    // SAFETY: `len > 0` implies `data` is non-null and holds `len` initialized `PollEntry`s.
    unsafe { std::slice::from_raw_parts_mut((*entries).data as *mut PollEntry, len) }
}

/// Removes all closed (`fd < 0`) entries in place and zeroes vacated slots so
/// Boehm GC does not retain references to closed handles (RFC-0013 §4.2 #3).
///
/// # Safety
///
/// `entries` must point at a valid `TyList` of [`PollEntry`] values whose
/// `handle` pointers are valid.
unsafe fn prune_closed(entries: *mut TyList) {
    // SAFETY: Caller guarantees `entries` and all entry handles are valid.
    unsafe { prune_where(entries, |entry| entry.fd() >= 0) };
}

/// Retains entries matching `keep` in place and zeroes vacated tail slots.
///
/// # Safety
///
/// `entries` must point at a valid `TyList` of [`PollEntry`] values.
unsafe fn prune_where<F: Fn(PollEntry) -> bool>(entries: *mut TyList, keep: F) {
    // SAFETY: Caller guarantees `entries` is valid.
    let slice = unsafe { entries_slice_mut(entries) };
    let mut write = 0usize;
    for read in 0..slice.len() {
        let entry = slice[read];
        if keep(entry) {
            slice[write] = entry;
            write += 1;
        }
    }
    for slot in &mut slice[write..] {
        *slot = PollEntry {
            token: 0,
            events: 0,
            is_listener: 0,
            handle: std::ptr::null_mut(),
        };
    }
    // SAFETY: `write <= len <= cap`.
    unsafe { (*entries).len = write as i64 };
}

/// Appends one [`PollEntry`] to `entries`, growing the GC-traced list if needed.
///
/// # Safety
///
/// `entries` must point at a valid `TyList` of [`PollEntry`] values.
unsafe fn push_entry(entries: *mut TyList, entry: PollEntry) {
    // SAFETY: Caller guarantees `entries` is valid.
    let len = unsafe { (*entries).len };
    let Some(needed) = len.checked_add(1) else {
        out_of_memory()
    };
    // SAFETY: `entries` is a well-formed `TyList` of `PollEntry` (`atomic = 0`).
    unsafe { ty_list_grow(entries, size_of::<PollEntry>() as i64, 0, needed) };
    // SAFETY: `ty_list_grow` ensured `cap >= len + 1`.
    unsafe {
        let dst = ((*entries).data as *mut PollEntry).add(len as usize);
        std::ptr::write(dst, entry);
        (*entries).len = needed;
    }
}

/// Registers a listener or stream handle after pruning closed entries and
/// checking for duplicate active `token` or `fd` (RFC-0013 §4.6 #2).
///
/// # Safety
///
/// `p` must be a valid [`TyPoller`] and `handle` a valid listener/stream pointer.
#[cfg(unix)]
unsafe fn register_entry(
    p: *mut TyPoller,
    handle: *mut u8,
    fd: i32,
    token: i64,
    events: i16,
    is_listener: u8,
) -> *mut TyIoError {
    // SAFETY: Caller guarantees `p` is valid.
    if unsafe { (*p).closed } != 0 {
        return net_error("poll", NetErrKind::Other, b"poller");
    }
    if fd < 0 {
        return net_error("poll", NetErrKind::Other, b"socket");
    }
    // SAFETY: `(*p).entries` is a valid `TyList` of `PollEntry`.
    let entries = unsafe { (*p).entries };
    // SAFETY: `entries` is valid.
    unsafe { prune_closed(entries) };
    // SAFETY: `entries` is valid; every remaining entry has `fd >= 0`.
    let active = unsafe { entries_slice_mut(entries) };
    for entry in active.iter() {
        // SAFETY: `entry.handle` is valid.
        let existing_fd = unsafe { entry.fd() };
        if entry.token == token || existing_fd == fd {
            return net_error("poll", NetErrKind::Other, b"poller");
        }
    }
    let entry = PollEntry {
        token,
        events,
        is_listener,
        handle,
    };
    // SAFETY: `entries` is valid and `entry` stays live on stack across growth.
    unsafe { push_entry(entries, entry) };
    std::ptr::null_mut()
}

/// Ensures `p.pollfds` holds at least `needed` [`PollFd`] elements (at least 1
/// so `poll(dummy, 0, timeout)` always receives a non-null pointer).
///
/// # Safety
///
/// `p` must point at a valid [`TyPoller`].
#[cfg(unix)]
unsafe fn ensure_pollfds_cap(p: *mut TyPoller, needed: usize) -> *mut PollFd {
    let want = needed.max(1);
    // SAFETY: Caller guarantees `p` is valid.
    let cap = unsafe { (*p).pollfds_cap.max(0) as usize };
    if cap >= want {
        // SAFETY: `cap >= 1` implies `pollfds` is a valid non-null allocation.
        return unsafe { (*p).pollfds as *mut PollFd };
    }
    let new_cap = want.max(8).max(cap.saturating_mul(2));
    let Some(bytes) = new_cap.checked_mul(size_of::<PollFd>()) else {
        out_of_memory()
    };
    let buf = ty_alloc_atomic(bytes);
    // SAFETY: `p` is valid and `buf` is a freshly allocated atomic block.
    unsafe {
        (*p).pollfds = buf;
        (*p).pollfds_cap = new_cap as i64;
    }
    buf as *mut PollFd
}

/// Drains all pending wake bytes from the non-blocking signal self-pipe until
/// `EAGAIN`/`EWOULDBLOCK` (RFC-0013 §4.6 #4).
#[cfg(unix)]
pub(crate) fn drain_wakeup_fd(fd: c_int) {
    let mut buf = [0u8; 64];
    loop {
        // SAFETY: `fd` is the non-blocking signal self-pipe read end and `buf`
        // has 64 writable bytes.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            continue;
        }
        if n < 0 && crate::errno::get() == libc::EINTR {
            continue;
        }
        break;
    }
}

/// Calls `poll(2)` honoring `timeout_ms` (`< 0` infinite, `0` non-blocking,
/// `> i32::MAX` looped against a monotonic deadline; never retries `EINTR`).
///
/// # Safety
///
/// `fds` must point to at least `max(nfds, 1)` valid [`PollFd`] slots.
#[cfg(unix)]
unsafe fn poll_with_timeout(fds: *mut PollFd, nfds: NFds, timeout_ms: i64) -> Result<c_int, c_int> {
    if timeout_ms < 0 {
        // SAFETY: Caller guarantees `fds` has room for `nfds` entries.
        let rc = unsafe { poll(fds, nfds, -1) };
        return if rc >= 0 {
            Ok(rc)
        } else {
            Err(crate::errno::get())
        };
    }
    if timeout_ms <= i64::from(c_int::MAX) {
        // SAFETY: Caller guarantees `fds` has room for `nfds` entries.
        let rc = unsafe { poll(fds, nfds, timeout_ms as c_int) };
        return if rc >= 0 {
            Ok(rc)
        } else {
            Err(crate::errno::get())
        };
    }
    let deadline = Instant::now().checked_add(Duration::from_millis(timeout_ms as u64));
    loop {
        let wait_ms = match deadline {
            Some(dl) => {
                let now = Instant::now();
                if now >= dl {
                    return Ok(0);
                }
                let ms = dl.duration_since(now).as_millis();
                if ms == 0 {
                    1
                } else {
                    ms.min(c_int::MAX as u128) as c_int
                }
            }
            None => c_int::MAX,
        };
        // SAFETY: Caller guarantees `fds` has room for `nfds` entries.
        let rc = unsafe { poll(fds, nfds, wait_ms) };
        if rc < 0 {
            return Err(crate::errno::get());
        }
        if rc > 0 {
            return Ok(rc);
        }
        if let Some(dl) = deadline
            && Instant::now() >= dl
        {
            return Ok(0);
        }
    }
}

/// Allocates one [`TyPollEvent`] on the atomic GC heap.
fn alloc_poll_event(token: i64, readable: u8, writable: u8) -> *mut TyPollEvent {
    let ptr = ty_alloc_atomic(size_of::<TyPollEvent>()) as *mut TyPollEvent;
    // SAFETY: `ty_alloc_atomic` returned a non-null aligned block of `size_of::<TyPollEvent>()`.
    unsafe {
        std::ptr::write(
            ptr,
            TyPollEvent {
                token,
                readable,
                writable,
            },
        );
    }
    ptr
}

/// Builds the result `list<PollEvent>` for all user slots with non-zero `revents`.
///
/// # Safety
///
/// `entries` must hold `n_entries` active entries and `user_fds` must hold
/// `n_entries` completed [`PollFd`]s from `poll(2)`.
#[cfg(unix)]
unsafe fn collect_ready_events(
    entries: &[PollEntry],
    user_fds: &[PollFd],
    ready_hint: c_int,
) -> *mut TyList {
    let cap = i64::from(ready_hint.max(0));
    let list = ty_list_new(size_of::<*mut TyPollEvent>() as i64, 0, cap);
    let err_bits = libc::POLLHUP | libc::POLLERR | libc::POLLNVAL;
    for (entry, pfd) in entries.iter().zip(user_fds.iter()) {
        if pfd.revents == 0 {
            continue;
        }
        let readable = u8::from((pfd.revents & (libc::POLLIN | err_bits)) != 0);
        let writable = u8::from((pfd.revents & (libc::POLLOUT | err_bits)) != 0);
        let ev = alloc_poll_event(entry.token, readable, writable);
        // SAFETY: `list` is a valid `TyList` of `*mut TyPollEvent` (`atomic = 0`).
        unsafe {
            let len = (*list).len;
            ty_list_grow(list, size_of::<*mut TyPollEvent>() as i64, 0, len + 1);
            let dst = ((*list).data as *mut *mut TyPollEvent).add(len as usize);
            std::ptr::write(dst, ev);
            (*list).len = len + 1;
        }
    }
    list
}

/// Allocates an empty GC-traced `list<PollEvent>`.
fn empty_event_list() -> *mut TyList {
    ty_list_new(size_of::<*mut TyPollEvent>() as i64, 0, 0)
}

/// Populates `fds` with the optional hidden signal wake fd at slot 0 followed
/// by each active user [`PollEntry`] (or a dummy slot when `total == 0`).
///
/// # Safety
///
/// `entries` handles must be valid and `fds` must have length `>= total.max(1)`.
#[cfg(unix)]
unsafe fn fill_pollfds(fds: &mut [PollFd], entries: &[PollEntry], wake_fd: Option<c_int>) {
    let offset = usize::from(wake_fd.is_some());
    if let Some(rfd) = wake_fd {
        fds[0] = PollFd {
            fd: rfd,
            events: libc::POLLIN,
            revents: 0,
        };
    } else if entries.is_empty() {
        fds[0] = PollFd {
            fd: -1,
            events: 0,
            revents: 0,
        };
    }
    for (i, entry) in entries.iter().enumerate() {
        // SAFETY: Caller guarantees `entry.handle` is valid.
        let fd = unsafe { entry.fd() };
        fds[offset + i] = PollFd {
            fd,
            events: entry.events,
            revents: 0,
        };
    }
}

/// Core implementation of `Poller.wait` parameterized by `wake_fd` so runtime
/// unit tests can exercise signal self-pipe wakeup and draining cleanly.
///
/// # Safety
///
/// `p` must point at a valid [`TyPoller`] and `out` at a writable pointer slot.
#[cfg(unix)]
pub(crate) unsafe fn poller_wait_with_wake(
    p: *mut TyPoller,
    timeout_ms: i64,
    wake_fd: Option<c_int>,
    out: *mut *mut u8,
) -> *mut TyIoError {
    // SAFETY: Caller guarantees `p` is valid.
    if unsafe { (*p).closed } != 0 {
        return net_error("poll", NetErrKind::Other, b"poller");
    }
    // SAFETY: `(*p).entries` is a valid `TyList`.
    let entries_list = unsafe { (*p).entries };
    // SAFETY: `entries_list` is valid.
    unsafe { prune_closed(entries_list) };
    // SAFETY: `entries_list` is valid.
    let entries = unsafe { entries_slice_mut(entries_list) };
    let offset = usize::from(wake_fd.is_some());
    let total = offset + entries.len();
    // SAFETY: `p` is valid.
    let fds_ptr = unsafe { ensure_pollfds_cap(p, total) };
    // SAFETY: `ensure_pollfds_cap` allocated at least `total.max(1)` `PollFd`s.
    let fds = unsafe { std::slice::from_raw_parts_mut(fds_ptr, total.max(1)) };
    // SAFETY: `fds` has length `total.max(1)` and all entry handles are valid.
    unsafe { fill_pollfds(fds, entries, wake_fd) };
    // SAFETY: `fds_ptr` has at least `total.max(1)` valid `PollFd`s.
    let ready = match unsafe { poll_with_timeout(fds_ptr, total as NFds, timeout_ms) } {
        Ok(0) => {
            // SAFETY: Caller guarantees `out` is writable.
            return unsafe { succeed(out, empty_event_list() as *mut u8) };
        }
        Ok(n) => n,
        Err(errno) if errno == libc::EINTR => {
            if let Some(rfd) = wake_fd {
                drain_wakeup_fd(rfd);
            }
            // SAFETY: Caller guarantees `out` is writable.
            return unsafe { succeed(out, empty_event_list() as *mut u8) };
        }
        Err(errno) => return net_error("poll", net_err_kind(errno), b"poller"),
    };
    if let Some(rfd) = wake_fd
        && (fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0
    {
        drain_wakeup_fd(rfd);
        // SAFETY: Caller guarantees `out` is writable.
        return unsafe { succeed(out, empty_event_list() as *mut u8) };
    }
    // SAFETY: `entries` and `fds[offset..total]` have matching length `entries.len()`.
    let list = unsafe { collect_ready_events(entries, &fds[offset..total], ready) };
    // SAFETY: Caller guarantees `out` is writable.
    unsafe { succeed(out, list as *mut u8) }
}

// ---------------------------------------------------------------------------
// Exported C-ABI entry points (RFC-0013 §4.9 #2)
// ---------------------------------------------------------------------------

/// `std.net.poller() -> Result<Poller, IoError>` (RFC-0013 §4.1, §4.2 #2).
///
/// # Safety
///
/// `out` must point at a writable pointer slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_poller_new(out: *mut *mut u8) -> *mut TyIoError {
    let entries = ty_list_new(size_of::<PollEntry>() as i64, 0, 0);
    let ptr = ty_alloc(size_of::<TyPoller>()) as *mut TyPoller;
    // SAFETY: `ty_alloc` returned a valid aligned block; `entries` stays live on stack.
    unsafe {
        std::ptr::write(
            ptr,
            TyPoller {
                closed: 0,
                entries,
                pollfds: std::ptr::null_mut(),
                pollfds_cap: 0,
            },
        );
        succeed(out, ptr as *mut u8)
    }
}

/// `Poller.register_listener(self, ln, token) -> Result<None, IoError>` (RFC-0013 §4.6 #2).
///
/// # Safety
///
/// `p` must point at a valid [`TyPoller`] and `ln` at a valid [`TyTcpListener`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_poller_register_listener(
    p: *mut TyPoller,
    ln: *mut TyTcpListener,
    token: i64,
) -> *mut TyIoError {
    #[cfg(unix)]
    {
        // SAFETY: Caller guarantees `ln` is valid.
        let fd = unsafe { (*ln).fd };
        // SAFETY: Caller guarantees `p` and `ln` are valid.
        unsafe { register_entry(p, ln.cast(), fd, token, libc::POLLIN, 1) }
    }
    #[cfg(not(unix))]
    {
        let _ = (p, ln, token);
        net_error("poll", NetErrKind::Other, b"poller")
    }
}

/// `Poller.register(self, s, token, readable, writable) -> Result<None, IoError>`
/// (RFC-0013 §4.6 #2).
///
/// # Safety
///
/// `p` must point at a valid [`TyPoller`] and `s` at a valid [`TyTcpStream`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_poller_register(
    p: *mut TyPoller,
    s: *mut TyTcpStream,
    token: i64,
    readable: u8,
    writable: u8,
) -> *mut TyIoError {
    #[cfg(unix)]
    {
        // SAFETY: Caller guarantees `s` is valid.
        let fd = unsafe { (*s).fd };
        let mask = interest_mask(readable, writable);
        // SAFETY: Caller guarantees `p` and `s` are valid.
        unsafe { register_entry(p, s.cast(), fd, token, mask, 0) }
    }
    #[cfg(not(unix))]
    {
        let _ = (p, s, token, readable, writable);
        net_error("poll", NetErrKind::Other, b"poller")
    }
}

/// `Poller.modify(self, token, readable, writable) -> Result<None, IoError>`
/// (RFC-0013 §4.6 #2).
///
/// # Safety
///
/// `p` must point at a valid [`TyPoller`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_poller_modify(
    p: *mut TyPoller,
    token: i64,
    readable: u8,
    writable: u8,
) -> *mut TyIoError {
    #[cfg(unix)]
    {
        // SAFETY: Caller guarantees `p` is valid.
        if unsafe { (*p).closed } != 0 {
            return net_error("poll", NetErrKind::Other, b"poller");
        }
        // SAFETY: `(*p).entries` is a valid `TyList`.
        let entries = unsafe { (*p).entries };
        // SAFETY: `entries` is valid.
        unsafe { prune_closed(entries) };
        // SAFETY: `entries` is valid.
        let active = unsafe { entries_slice_mut(entries) };
        for entry in active.iter_mut() {
            if entry.token == token {
                if entry.is_listener != 0 {
                    return net_error("poll", NetErrKind::Other, b"poller");
                }
                entry.events = interest_mask(readable, writable);
                return std::ptr::null_mut();
            }
        }
        net_error("poll", NetErrKind::NotFound, b"poller")
    }
    #[cfg(not(unix))]
    {
        let _ = (p, token, readable, writable);
        net_error("poll", NetErrKind::Other, b"poller")
    }
}

/// `Poller.unregister(self, token)` (RFC-0013 §4.6 #2).
///
/// # Safety
///
/// `p` must point at a valid [`TyPoller`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_poller_unregister(p: *mut TyPoller, token: i64) {
    // SAFETY: Caller guarantees `p` is valid.
    if unsafe { (*p).closed } != 0 {
        return;
    }
    // SAFETY: `(*p).entries` is valid and every entry handle is valid.
    unsafe {
        prune_where((*p).entries, |entry| {
            entry.fd() >= 0 && entry.token != token
        });
    }
}

/// `Poller.wait(self, timeout_ms) -> Result<list<PollEvent>, IoError>`
/// (RFC-0013 §4.6 #3–#4).
///
/// # Safety
///
/// `p` must point at a valid [`TyPoller`] and `out` at a writable pointer slot.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_poller_wait(
    p: *mut TyPoller,
    timeout_ms: i64,
    out: *mut *mut u8,
) -> *mut TyIoError {
    #[cfg(unix)]
    // SAFETY: Caller guarantees `p` and `out` are valid.
    unsafe {
        poller_wait_with_wake(p, timeout_ms, crate::signal::signal_wakeup_fd(), out)
    }
    #[cfg(not(unix))]
    {
        let _ = (p, timeout_ms, out);
        net_error("poll", NetErrKind::Other, b"poller")
    }
}

/// `Poller.close(self)` (RFC-0013 §4.2 #3).
///
/// # Safety
///
/// `p` must point at a valid [`TyPoller`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_poller_close(p: *mut TyPoller) {
    // SAFETY: Caller guarantees `p` is valid.
    unsafe {
        (*p).closed = 1;
        prune_where((*p).entries, |_| false);
    }
}

/// `PollEvent.token(self) -> int` (RFC-0013 §4.9 #2).
///
/// # Safety
///
/// `ev` must point at a valid [`TyPollEvent`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_event_token(ev: *const TyPollEvent) -> i64 {
    // SAFETY: Caller guarantees `ev` is valid.
    unsafe { (*ev).token }
}

/// `PollEvent.is_readable(self) -> bool` (RFC-0013 §4.9 #2).
///
/// # Safety
///
/// `ev` must point at a valid [`TyPollEvent`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_event_is_readable(ev: *const TyPollEvent) -> u8 {
    // SAFETY: Caller guarantees `ev` is valid.
    unsafe { (*ev).readable }
}

/// `PollEvent.is_writable(self) -> bool` (RFC-0013 §4.9 #2).
///
/// # Safety
///
/// `ev` must point at a valid [`TyPollEvent`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_net_event_is_writable(ev: *const TyPollEvent) -> u8 {
    // SAFETY: Caller guarantees `ev` is valid.
    unsafe { (*ev).writable }
}

#[cfg(test)]
#[path = "poller_tests.rs"]
mod tests;
