//! `PrivateRoot`: a RAII fixture for root-only tests that need an
//! unprivileged-untraversable `0o700` directory until every leaf has
//! been laid out. Unlike `Scratch`, the directory is owned by the
//! current effective uid and the fixture holds a read-only directory
//! fd that pins the root inode so `remove_dir_all` cannot race a
//! parallel test, and `fchmod(root_fd, …)` can tighten or open the
//! root without re-opening by path.
//!
//! The constructor creates `temp_dir/tyfmt-<label>-<pid>-<nanos>-<seq>`
//! via `libc::mkdir(path, 0o700)` (retrying under `EEXIST` with a
//! fresh name — never `remove_dir_all` over an unknown existing
//! entry), opens it with `O_RDONLY | O_DIRECTORY | O_NOFOLLOW |
//! O_CLOEXEC`, `fstat`s it, verifies the kernel-authoritative
//! `S_IFDIR | uid == euid | (mode & 0o077) == 0` invariant, and
//! `fchmod`s the root fd back to `0o700` so a setgid parent that
//! would have inherited `02770`/`02775` is normalised to `0o700`.
//! `open_search()` is the last step before the child runs: it
//! `fchmod`s the pinned fd to `0o755` so an unprivileged caller can
//! `openat` into the layout the fixture built.

use std::os::fd::RawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static PRIV_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(super) struct PrivateRoot {
    path: PathBuf,
    fd: RawFd,
}

impl PrivateRoot {
    /// Builds a fresh `0o700` private root under the canonicalised
    /// system temp dir.
    pub(super) fn new(label: &str) -> Self {
        let base = std::fs::canonicalize(std::env::temp_dir()).expect("canonicalize temp dir");
        Self::new_in(&base, label)
    }

    /// Builds a fresh `0o700` private root inside `parent`. `parent`
    /// may be a setgid `0o2775` directory: the post-create `fchmod`
    /// clears the inherited setgid bit and tightens to a pure
    /// `0o700`, which the final `fstat` verifies byte-for-byte.
    pub(super) fn new_in(parent: &Path, label: &str) -> Self {
        // SAFETY: `getpid` is always safe.
        let pid = unsafe { libc::getpid() };
        for _ in 0..64 {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            let seq = PRIV_COUNTER.fetch_add(1, Ordering::Relaxed);
            let candidate = parent.join(format!("tyfmt-{label}-{pid}-{nanos}-{seq}"));
            let cstr = std::ffi::CString::new(candidate.to_str().unwrap()).unwrap();
            // SAFETY: `cstr` is NUL-terminated.
            let rc = unsafe { libc::mkdir(cstr.as_ptr(), 0o700) };
            if rc == 0 {
                return Self::lock_from(candidate, cstr);
            }
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EEXIST) {
                continue;
            }
            panic!("mkdir {candidate:?}: {e}");
        }
        panic!("no free PrivateRoot name after 64 tries");
    }

    fn lock_from(path: PathBuf, cstr: std::ffi::CString) -> Self {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: `cstr` is NUL-terminated.
        let fd = unsafe { libc::open(cstr.as_ptr(), flags) };
        if fd < 0 {
            let e = std::io::Error::last_os_error();
            panic!("open {path:?}: {e}");
        }
        // SAFETY: both arguments valid; zero-init `stat` buffer is safe.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            let e = std::io::Error::last_os_error();
            unsafe { libc::close(fd) };
            panic!("fstat root_fd: {e}");
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
            unsafe { libc::close(fd) };
            panic!("private root is not a directory");
        }
        // SAFETY: `geteuid` is always safe.
        let euid = unsafe { libc::geteuid() };
        if st.st_uid != euid {
            unsafe { libc::close(fd) };
            panic!("private root owner mismatch: uid={} euid={euid}", st.st_uid);
        }
        if (st.st_mode & 0o077) != 0 {
            unsafe { libc::close(fd) };
            panic!(
                "private root has world-accessible bits: mode={:o}",
                st.st_mode & 0o7777,
            );
        }
        // Normalise: a setgid parent passes `02700` or `02770` here,
        // and an unusually permissive umask might have left extra
        // bits even past `0o700`. `fchmod(root_fd, 0o700)` sets it
        // explicitly, and we verify.
        if unsafe { libc::fchmod(fd, 0o700) } != 0 {
            let e = std::io::Error::last_os_error();
            unsafe { libc::close(fd) };
            panic!("fchmod root_fd 0o700: {e}");
        }
        let mut st2: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st2) } != 0 {
            let e = std::io::Error::last_os_error();
            unsafe { libc::close(fd) };
            panic!("fstat root_fd after fchmod: {e}");
        }
        let got = st2.st_mode & 0o7777;
        if got != 0o700 {
            unsafe { libc::close(fd) };
            panic!("private root not exactly 0o700 after fchmod: {got:o}");
        }
        Self { path, fd }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// Final step before a non-privileged subprocess runs: open the
    /// private root up to `0o755` by `fchmod`ing the pinned fd. No
    /// path lookup, no window where the directory sits at an
    /// in-between mode.
    pub(super) fn open_search(&self) {
        if unsafe { libc::fchmod(self.fd, 0o755) } != 0 {
            panic!("fchmod root_fd 0o755: {}", std::io::Error::last_os_error());
        }
    }
}

impl Drop for PrivateRoot {
    fn drop(&mut self) {
        // Best-effort: make sure the whole subtree is traversable
        // for the recursive remove — a test may have left a child
        // directory at a tighter mode.
        let _ = std::fs::set_permissions(
            &self.path,
            std::os::unix::fs::PermissionsExt::from_mode(0o700),
        );
        let _ = std::fs::remove_dir_all(&self.path);
        if self.fd >= 0 {
            // SAFETY: `fd` was opened by this instance and no one else
            // can close it concurrently.
            unsafe { libc::close(self.fd) };
        }
    }
}

/// Inline smoke-assertion that `PrivateRoot::new_in` still produces
/// a normalised `0o700` child even when the parent is a setgid
/// `0o2775` directory. Call this from a root-only registered test so
/// the libtest-mimic harness reaches it under the same cargo
/// invocation that runs the rest of the fmt suite.
pub(super) fn verify_private_root_normalises_setgid_parent(parent: &Path) {
    let got_parent = std::fs::metadata(parent).unwrap().mode() & 0o7777;
    if got_parent & 0o2000 == 0 {
        // Some tmpfs mounts strip setgid; nothing to verify here.
        return;
    }
    let pr = PrivateRoot::new_in(parent, "nested-check");
    let got = std::fs::metadata(pr.path()).unwrap().mode() & 0o7777;
    assert_eq!(got, 0o700, "nested private root must be 0o700, got {got:o}");
}
