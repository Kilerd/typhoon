//! Low-level POSIX primitives for `std.process` (`posix_spawn` / `posix_spawnp`,
//! asymmetric `FD_CLOEXEC` pipes, `poll(2)` I/O multiplexing, `SIGINT` guard,
//! and wait-status decoding, RFC-0017 §4.3–§4.6).

use std::ffi::{CStr, CString, c_char, c_int};
use std::mem::MaybeUninit;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::ptr;

use crate::blocking::{MAX_WRITE_CHUNK, NFds, POLLIN, POLLOUT, PollFd, poll};
use crate::io::{IO_CHUNK_SIZE, IoErrKind};

// ---------------------------------------------------------------------------
// Wait-status decoding (RFC-0017 §4.2 #7, §4.10 #2)
// ---------------------------------------------------------------------------

pub(super) fn decode_code(raw: i32) -> i64 {
    if libc::WIFEXITED(raw) {
        libc::WEXITSTATUS(raw) as i64
    } else {
        -1
    }
}

pub(super) fn decode_signal(raw: i32) -> i64 {
    if libc::WIFSIGNALED(raw) {
        libc::WTERMSIG(raw) as i64
    } else {
        -1
    }
}

pub(super) fn decode_success(raw: i32) -> u8 {
    u8::from(libc::WIFEXITED(raw) && libc::WEXITSTATUS(raw) == 0)
}

pub(super) fn decode_exit_code(raw: i32) -> i64 {
    if libc::WIFEXITED(raw) {
        libc::WEXITSTATUS(raw) as i64
    } else if libc::WIFSIGNALED(raw) {
        let sig = libc::WTERMSIG(raw);
        if (1..=127).contains(&sig) {
            (128 + sig) as i64
        } else {
            1
        }
    } else {
        1
    }
}

// ---------------------------------------------------------------------------
// Process environment access and `envp` construction (RFC-0017 §4.3 #2)
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn current_environ() -> *const *const c_char {
    unsafe extern "C" {
        static mut environ: *const *const c_char;
    }
    // SAFETY: `environ` is the libc process environment pointer. Typhoon's
    // runtime never mutates `environ`; any `@link` C code is responsible for
    // not mutating `environ` concurrently with `std.process` calls.
    unsafe { (&raw const environ).read() }
}

#[cfg(target_os = "macos")]
fn current_environ() -> *const *const c_char {
    unsafe extern "C" {
        fn _NSGetEnviron() -> *mut *const *const c_char;
    }
    // SAFETY: `_NSGetEnviron()` returns a valid pointer to the process's
    // `environ` pointer on macOS.
    unsafe { *_NSGetEnviron() }
}

/// Owned or borrowed `envp` table passed to `posix_spawn` / `posix_spawnp`.
pub(super) enum EnvStorage {
    Inherited(*const *const c_char),
    Built {
        _entries: Vec<Vec<u8>>,
        ptrs: Vec<*mut c_char>,
    },
}

impl EnvStorage {
    pub(super) fn as_ptr(&self) -> *const *mut c_char {
        match self {
            EnvStorage::Inherited(p) => (*p).cast(),
            EnvStorage::Built { ptrs, .. } => ptrs.as_ptr(),
        }
    }
}

/// Builds the child `envp` vector, borrowing `environ` with zero copies when
/// inheriting unmodified.
pub(super) fn build_envp(inherit_env: bool, overrides: &[(Vec<u8>, Vec<u8>)]) -> EnvStorage {
    if inherit_env && overrides.is_empty() {
        let env = current_environ();
        if !env.is_null() {
            return EnvStorage::Inherited(env);
        }
        return EnvStorage::Built {
            _entries: Vec::new(),
            ptrs: vec![ptr::null_mut()],
        };
    }
    let mut entries: Vec<Vec<u8>> = Vec::new();
    if inherit_env {
        let mut cursor = current_environ();
        if !cursor.is_null() {
            // SAFETY: `environ` is a NULL-terminated array of NUL-terminated
            // C strings valid for the lifetime of the single-threaded process.
            unsafe {
                while !(*cursor).is_null() {
                    let bytes = CStr::from_ptr(*cursor).to_bytes_with_nul();
                    entries.push(bytes.to_vec());
                    cursor = cursor.add(1);
                }
            }
        }
    }
    for (name, val) in overrides {
        let mut line = Vec::with_capacity(name.len() + 1 + val.len() + 1);
        line.extend_from_slice(name);
        line.push(b'=');
        line.extend_from_slice(val);
        line.push(0);
        entries.retain(|existing| env_key(existing) != name.as_slice());
        entries.push(line);
    }
    let mut ptrs: Vec<*mut c_char> = entries
        .iter()
        .map(|line| line.as_ptr().cast_mut().cast())
        .collect();
    ptrs.push(ptr::null_mut());
    EnvStorage::Built {
        _entries: entries,
        ptrs,
    }
}

pub(super) fn env_key(entry: &[u8]) -> &[u8] {
    let bytes = entry.strip_suffix(&[0]).unwrap_or(entry);
    match bytes.iter().position(|&b| b == b'=') {
        Some(idx) => &bytes[..idx],
        None => bytes,
    }
}

// ---------------------------------------------------------------------------
// Asymmetric pipes and `/dev/null` (RFC-0017 §4.5 #3)
// ---------------------------------------------------------------------------

/// Creates a pipe `(parent_fd, child_fd)` where both ends carry `FD_CLOEXEC`
/// and **only** `parent_fd` has `O_NONBLOCK` set (child end remains blocking).
#[cfg(target_os = "linux")]
pub(super) fn create_process_pipe(parent_is_write: bool) -> Result<(OwnedFd, OwnedFd), IoErrKind> {
    let mut fds = [-1 as c_int; 2];
    // SAFETY: `fds` is a valid writable 2-element `c_int` array.
    if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
        return Err(IoErrKind::from_errno(crate::errno::get()));
    }
    // SAFETY: `pipe2` returned `0`, so both descriptors are newly opened and unique.
    let (read_fd, write_fd) =
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    let (parent_fd, child_fd) = if parent_is_write {
        (write_fd, read_fd)
    } else {
        (read_fd, write_fd)
    };
    set_nonblocking(parent_fd.as_raw_fd())?;
    Ok((parent_fd, child_fd))
}

/// Creates a pipe `(parent_fd, child_fd)` on macOS where both ends carry
/// `FD_CLOEXEC` and **only** `parent_fd` has `O_NONBLOCK` set.
#[cfg(target_os = "macos")]
pub(super) fn create_process_pipe(parent_is_write: bool) -> Result<(OwnedFd, OwnedFd), IoErrKind> {
    let mut fds = [-1 as c_int; 2];
    // SAFETY: `fds` is a valid writable 2-element `c_int` array.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(IoErrKind::from_errno(crate::errno::get()));
    }
    // SAFETY: `pipe` returned `0`, so both descriptors are newly opened and unique.
    let (read_fd, write_fd) =
        unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    for fd in [read_fd.as_raw_fd(), write_fd.as_raw_fd()] {
        // SAFETY: `fd` is an open pipe descriptor owned by this function.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
            return Err(IoErrKind::from_errno(crate::errno::get()));
        }
    }
    let (parent_fd, child_fd) = if parent_is_write {
        (write_fd, read_fd)
    } else {
        (read_fd, write_fd)
    };
    set_nonblocking(parent_fd.as_raw_fd())?;
    Ok((parent_fd, child_fd))
}

fn set_nonblocking(fd: c_int) -> Result<(), IoErrKind> {
    // SAFETY: `fd` is a valid open descriptor; `F_GETFL` takes no extra args.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if flags < 0 {
        return Err(IoErrKind::from_errno(crate::errno::get()));
    }
    // SAFETY: `fd` is a valid open descriptor and `flags` came from `F_GETFL`.
    if unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
        return Err(IoErrKind::from_errno(crate::errno::get()));
    }
    Ok(())
}

pub(super) fn open_dev_null_readonly() -> Result<OwnedFd, IoErrKind> {
    loop {
        // SAFETY: `c"/dev/null"` is a static NUL-terminated path.
        let fd = unsafe { libc::open(c"/dev/null".as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
        if fd >= 0 {
            // SAFETY: `open` returned a newly opened unique descriptor.
            return Ok(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        let err = crate::errno::get();
        if err != libc::EINTR {
            return Err(IoErrKind::from_errno(err));
        }
    }
}

// ---------------------------------------------------------------------------
// `posix_spawn` attributes, file actions, and `SIGINT` guard (§4.4–§4.5)
// ---------------------------------------------------------------------------

pub(super) struct SpawnAttr {
    raw: libc::posix_spawnattr_t,
}

impl SpawnAttr {
    /// Initializes `posix_spawnattr_t` restoring `SIGPIPE` to `SIG_DFL` and
    /// clearing the child's signal mask (RFC-0017 §4.4 #1).
    pub(super) fn new() -> Result<Self, IoErrKind> {
        let mut raw = MaybeUninit::<libc::posix_spawnattr_t>::uninit();
        // SAFETY: `raw` is a valid writable `posix_spawnattr_t` buffer.
        let rc = unsafe { libc::posix_spawnattr_init(raw.as_mut_ptr()) };
        if rc != 0 {
            return Err(IoErrKind::from_errno(rc));
        }
        // SAFETY: `posix_spawnattr_init` succeeded, so `raw` is initialized.
        let mut attr = Self {
            raw: unsafe { raw.assume_init() },
        };
        let flags = (libc::POSIX_SPAWN_SETSIGDEF | libc::POSIX_SPAWN_SETSIGMASK) as libc::c_short;
        // SAFETY: `attr.raw` is an initialized `posix_spawnattr_t`.
        let rc = unsafe { libc::posix_spawnattr_setflags(&mut attr.raw, flags) };
        if rc != 0 {
            return Err(IoErrKind::from_errno(rc));
        }
        // SAFETY: `attr.raw` was initialized by `posix_spawnattr_init` above,
        // and `sigset_t` is a POD C struct initialized via `sigemptyset` /
        // `sigaddset` before being passed to `posix_spawnattr_setsigdefault`
        // and `posix_spawnattr_setsigmask`.
        unsafe {
            let mut sigdef: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut sigdef);
            libc::sigaddset(&mut sigdef, libc::SIGPIPE);
            let rc = libc::posix_spawnattr_setsigdefault(&mut attr.raw, &sigdef);
            if rc != 0 {
                return Err(IoErrKind::from_errno(rc));
            }
            let mut sigmask: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut sigmask);
            let rc = libc::posix_spawnattr_setsigmask(&mut attr.raw, &sigmask);
            if rc != 0 {
                return Err(IoErrKind::from_errno(rc));
            }
        }
        Ok(attr)
    }
}

impl Drop for SpawnAttr {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was initialized by `posix_spawnattr_init`.
        unsafe {
            let _ = libc::posix_spawnattr_destroy(&mut self.raw);
        }
    }
}

pub(super) struct FileActions {
    raw: libc::posix_spawn_file_actions_t,
}

impl FileActions {
    pub(super) fn new() -> Result<Self, IoErrKind> {
        let mut raw = MaybeUninit::<libc::posix_spawn_file_actions_t>::uninit();
        // SAFETY: `raw` is a valid writable `posix_spawn_file_actions_t` buffer.
        let rc = unsafe { libc::posix_spawn_file_actions_init(raw.as_mut_ptr()) };
        if rc != 0 {
            return Err(IoErrKind::from_errno(rc));
        }
        // SAFETY: `posix_spawn_file_actions_init` succeeded.
        Ok(Self {
            raw: unsafe { raw.assume_init() },
        })
    }

    pub(super) fn add_redirect(
        &mut self,
        child_fd: c_int,
        target: c_int,
        parent_fd: Option<c_int>,
    ) -> Result<(), IoErrKind> {
        // RFC-0017 §4.5 #2: `init_process()` ensures standard fds 0..=2 are
        // open, so every runtime-created pipe or `/dev/null` descriptor is > 2.
        debug_assert!(child_fd > 2 && parent_fd.is_none_or(|p| p > 2));
        // SAFETY: `self.raw` is initialized; `child_fd` and `target` are valid fd numbers.
        let rc = unsafe { libc::posix_spawn_file_actions_adddup2(&mut self.raw, child_fd, target) };
        if rc != 0 {
            return Err(IoErrKind::from_errno(rc));
        }
        if child_fd != target {
            // SAFETY: `self.raw` is initialized and `child_fd` is distinct from `target`.
            let rc = unsafe { libc::posix_spawn_file_actions_addclose(&mut self.raw, child_fd) };
            if rc != 0 {
                return Err(IoErrKind::from_errno(rc));
            }
        }
        if let Some(pfd) = parent_fd
            && pfd != target
        {
            // SAFETY: `self.raw` is initialized; closing `pfd` in child is defense-in-depth.
            let rc = unsafe { libc::posix_spawn_file_actions_addclose(&mut self.raw, pfd) };
            if rc != 0 {
                return Err(IoErrKind::from_errno(rc));
            }
        }
        Ok(())
    }
}

impl Drop for FileActions {
    fn drop(&mut self) {
        // SAFETY: `self.raw` was initialized by `posix_spawn_file_actions_init`.
        unsafe {
            let _ = libc::posix_spawn_file_actions_destroy(&mut self.raw);
        }
    }
}

extern "C" fn noop_sigint(_: c_int) {}

/// Guards `SIGINT` while `Command.status()` waits on a child (RFC-0017 §4.4 #2).
pub(super) struct SigintGuard {
    prev: libc::sigaction,
    installed: bool,
}

impl SigintGuard {
    pub(super) fn install() -> Result<Self, IoErrKind> {
        // SAFETY: `sigaction` is a POD C struct; querying `SIGINT` writes `prev`.
        let mut prev: libc::sigaction = unsafe { std::mem::zeroed() };
        // SAFETY: `prev` is writable and `SIGINT` is a valid signal number.
        if unsafe { libc::sigaction(libc::SIGINT, ptr::null(), &mut prev) } != 0 {
            return Err(IoErrKind::from_errno(crate::errno::get()));
        }
        if prev.sa_sigaction != libc::SIG_DFL {
            return Ok(Self {
                prev,
                installed: false,
            });
        }
        // SAFETY: `sigaction` is a POD C struct; `noop_sigint` is an `extern "C"` fn.
        let mut sa: libc::sigaction = unsafe { std::mem::zeroed() };
        sa.sa_sigaction = noop_sigint as *const () as usize;
        // SAFETY: `sa.sa_mask` is a valid `sigset_t`.
        unsafe { libc::sigemptyset(&mut sa.sa_mask) };
        sa.sa_flags = 0;
        // SAFETY: `sa` is initialized and `SIGINT` is a valid signal number.
        if unsafe { libc::sigaction(libc::SIGINT, &sa, ptr::null_mut()) } != 0 {
            return Err(IoErrKind::from_errno(crate::errno::get()));
        }
        Ok(Self {
            prev,
            installed: true,
        })
    }
}

impl Drop for SigintGuard {
    fn drop(&mut self) {
        if self.installed {
            // SAFETY: `self.prev` was populated by `sigaction` in `install()`.
            let _ = unsafe { libc::sigaction(libc::SIGINT, &self.prev, ptr::null_mut()) };
        }
    }
}

pub(super) fn spawn_child(
    program: &CString,
    has_slash: bool,
    argv: *const *mut c_char,
    envp: *const *mut c_char,
    actions: &FileActions,
    attr: &SpawnAttr,
) -> Result<libc::pid_t, IoErrKind> {
    let mut pid: libc::pid_t = 0;
    // SAFETY: `program` is NUL-terminated; `argv` and `envp` are NULL-terminated
    // arrays of NUL-terminated strings; `actions.raw` and `attr.raw` are valid.
    let rc = unsafe {
        if has_slash {
            libc::posix_spawn(
                &mut pid,
                program.as_ptr(),
                &actions.raw,
                &attr.raw,
                argv,
                envp,
            )
        } else {
            libc::posix_spawnp(
                &mut pid,
                program.as_ptr(),
                &actions.raw,
                &attr.raw,
                argv,
                envp,
            )
        }
    };
    if rc != 0 {
        return Err(IoErrKind::from_errno(rc));
    }
    Ok(pid)
}

// ---------------------------------------------------------------------------
// `poll(2)` I/O multiplexing, `waitpid`, and error reaping (RFC-0017 §4.6)
// ---------------------------------------------------------------------------

pub(super) enum PollIoError {
    Io(IoErrKind),
    Oom,
}

#[derive(Clone, Copy)]
enum SlotKind {
    Stdin,
    Stdout,
    Stderr,
}

pub(super) fn checked_append(dst: &mut Vec<u8>, src: &[u8]) -> Result<(), PollIoError> {
    let Some(new_len) = dst.len().checked_add(src.len()) else {
        return Err(PollIoError::Oom);
    };
    if new_len > isize::MAX as usize || i64::try_from(new_len).is_err() {
        return Err(PollIoError::Oom);
    }
    if dst.try_reserve(src.len()).is_err() {
        return Err(PollIoError::Oom);
    }
    dst.extend_from_slice(src);
    Ok(())
}

fn step_stdin_write(
    stdin_fd: &mut Option<OwnedFd>,
    stdin_bytes: &[u8],
    stdin_off: &mut usize,
) -> Result<(), PollIoError> {
    let Some(fd) = stdin_fd.as_ref() else {
        return Ok(());
    };
    let remaining = &stdin_bytes[*stdin_off..];
    let to_write = remaining.len().min(MAX_WRITE_CHUNK);
    // SAFETY: `fd` is an open non-blocking pipe write end and `remaining` has
    // at least `to_write` readable bytes.
    let n = unsafe { libc::write(fd.as_raw_fd(), remaining.as_ptr().cast(), to_write) };
    if n > 0 {
        *stdin_off += n as usize;
        if *stdin_off >= stdin_bytes.len() {
            *stdin_fd = None;
        }
        return Ok(());
    }
    if n == 0 {
        *stdin_fd = None;
        return Ok(());
    }
    let err = crate::errno::get();
    if err == libc::EINTR || err == libc::EAGAIN || err == libc::EWOULDBLOCK {
        return Ok(());
    }
    if err == libc::EPIPE {
        *stdin_fd = None;
        return Ok(());
    }
    Err(PollIoError::Io(IoErrKind::from_errno(err)))
}

fn step_pipe_read(
    pipe_fd: &mut Option<OwnedFd>,
    buf: &mut Vec<u8>,
    chunk: &mut [u8],
) -> Result<(), PollIoError> {
    let Some(fd) = pipe_fd.as_ref() else {
        return Ok(());
    };
    // SAFETY: `fd` is an open non-blocking pipe read end and `chunk` is writable.
    let n = unsafe { libc::read(fd.as_raw_fd(), chunk.as_mut_ptr().cast(), chunk.len()) };
    if n > 0 {
        return checked_append(buf, &chunk[..n as usize]);
    }
    if n == 0 {
        *pipe_fd = None;
        return Ok(());
    }
    let err = crate::errno::get();
    if err == libc::EINTR || err == libc::EAGAIN || err == libc::EWOULDBLOCK {
        return Ok(());
    }
    Err(PollIoError::Io(IoErrKind::from_errno(err)))
}

fn build_poll_fds(
    stdin_fd: Option<&OwnedFd>,
    stdout_fd: Option<&OwnedFd>,
    stderr_fd: Option<&OwnedFd>,
) -> ([PollFd; 3], [SlotKind; 3], usize) {
    let mut fds = [PollFd {
        fd: -1,
        events: 0,
        revents: 0,
    }; 3];
    let mut slots = [SlotKind::Stdin; 3];
    let mut nfds = 0usize;
    if let Some(fd) = stdin_fd {
        fds[nfds] = PollFd {
            fd: fd.as_raw_fd(),
            events: POLLOUT,
            revents: 0,
        };
        slots[nfds] = SlotKind::Stdin;
        nfds += 1;
    }
    if let Some(fd) = stdout_fd {
        fds[nfds] = PollFd {
            fd: fd.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        };
        slots[nfds] = SlotKind::Stdout;
        nfds += 1;
    }
    if let Some(fd) = stderr_fd {
        fds[nfds] = PollFd {
            fd: fd.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        };
        slots[nfds] = SlotKind::Stderr;
        nfds += 1;
    }
    (fds, slots, nfds)
}

pub(super) fn poll_io(
    mut stdin_fd: Option<OwnedFd>,
    stdin_bytes: &[u8],
    mut stdout_fd: Option<OwnedFd>,
    mut stderr_fd: Option<OwnedFd>,
) -> Result<(Vec<u8>, Vec<u8>), PollIoError> {
    let mut stdin_off = 0usize;
    let mut stdout_buf = Vec::new();
    let mut stderr_buf = Vec::new();
    let mut chunk = Vec::new();
    if chunk.try_reserve_exact(IO_CHUNK_SIZE).is_err() {
        return Err(PollIoError::Oom);
    }
    chunk.resize(IO_CHUNK_SIZE, 0);

    while stdin_fd.is_some() || stdout_fd.is_some() || stderr_fd.is_some() {
        let (mut fds, slots, nfds) =
            build_poll_fds(stdin_fd.as_ref(), stdout_fd.as_ref(), stderr_fd.as_ref());
        // SAFETY: `fds` holds `nfds <= 3` valid `PollFd` entries.
        let rc = unsafe { poll(fds.as_mut_ptr(), nfds as NFds, -1) };
        if rc < 0 {
            let err = crate::errno::get();
            if err == libc::EINTR {
                continue;
            }
            return Err(PollIoError::Io(IoErrKind::from_errno(err)));
        }
        for i in 0..nfds {
            let revents = fds[i].revents;
            if revents == 0 {
                continue;
            }
            if revents & libc::POLLNVAL != 0 {
                return Err(PollIoError::Io(IoErrKind::Other));
            }
            match slots[i] {
                SlotKind::Stdin if revents & (POLLOUT | libc::POLLHUP | libc::POLLERR) != 0 => {
                    step_stdin_write(&mut stdin_fd, stdin_bytes, &mut stdin_off)?;
                }
                SlotKind::Stdout if revents & (POLLIN | libc::POLLHUP | libc::POLLERR) != 0 => {
                    step_pipe_read(&mut stdout_fd, &mut stdout_buf, &mut chunk)?;
                }
                SlotKind::Stderr if revents & (POLLIN | libc::POLLHUP | libc::POLLERR) != 0 => {
                    step_pipe_read(&mut stderr_fd, &mut stderr_buf, &mut chunk)?;
                }
                _ => {}
            }
        }
    }
    Ok((stdout_buf, stderr_buf))
}

pub(super) fn wait_child(pid: libc::pid_t) -> Result<i32, IoErrKind> {
    let mut raw_status: c_int = 0;
    loop {
        // SAFETY: `pid` is our spawned child and `raw_status` is writable.
        let rc = unsafe { libc::waitpid(pid, &mut raw_status, 0) };
        if rc >= 0 {
            return Ok(raw_status);
        }
        let err = crate::errno::get();
        if err != libc::EINTR {
            return Err(IoErrKind::from_errno(err));
        }
    }
}

pub(super) fn reap_after_error(pid: libc::pid_t) {
    // SAFETY: `pid` is a child spawned by this process and not yet reaped.
    let _ = unsafe { libc::kill(pid, libc::SIGKILL) };
    let mut raw_status: c_int = 0;
    loop {
        // SAFETY: `pid` is our spawned child and `raw_status` is writable.
        let rc = unsafe { libc::waitpid(pid, &mut raw_status, 0) };
        if rc >= 0 {
            return;
        }
        if crate::errno::get() != libc::EINTR {
            return;
        }
    }
}
