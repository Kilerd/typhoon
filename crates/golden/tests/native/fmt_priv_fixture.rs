//! `PrivateRoot`: a RAII fixture for root-only tests that need an
//! unprivileged-untraversable directory until every leaf has been
//! laid out. The fixture keeps the directory `0o700` for the whole
//! setup phase, anchors its identity through a pinned read-only
//! directory fd, and performs its teardown entirely through `*at`
//! syscalls so no path lookup can be raced to another target: at
//! `Drop` the fixture `fstatat`s the entry under its parent fd, and
//! only `unlinkat` the entry when the `(dev, ino)` still match the
//! identity we captured at construction. A substitution between
//! construction and `Drop` leaves the impostor on disk untouched and
//! emits a warning instead of unlinking it.

use std::ffi::CString;
use std::os::fd::RawFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static PRIV_COUNTER: AtomicU64 = AtomicU64::new(0);

/// `InitGuard` protects the half-built directory during
/// `PrivateRoot::new_in`: `mkdirat` succeeded but one of the later
/// gates (`openat`, `fstat`, `fchmod`) has not yet — the `(dev, ino)`
/// identity may or may not be known. `record_ident` arms a
/// safe teardown; `disarm` makes a successful construction a no-op.
struct InitGuard {
    parent_fd: RawFd,
    dir_name: CString,
    verified_ident: Option<(u64, u64)>,
    armed: bool,
}

impl InitGuard {
    fn new(parent_fd: RawFd, dir_name: CString) -> Self {
        Self {
            parent_fd,
            dir_name,
            verified_ident: None,
            armed: true,
        }
    }

    fn record_ident(&mut self, dev: u64, ino: u64) {
        self.verified_ident = Some((dev, ino));
    }

    fn disarm(mut self) {
        self.armed = false;
    }
}

impl Drop for InitGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        match self.verified_ident {
            None => {
                eprintln!(
                    "PrivateRoot init failed before identity capture — leaving {:?} on disk",
                    self.dir_name,
                );
            }
            Some((dev, ino)) => {
                // SAFETY: zero-init stat is valid.
                let mut st: libc::stat = unsafe { std::mem::zeroed() };
                // SAFETY: fd is open, cstr is NUL-terminated.
                let rc = unsafe {
                    libc::fstatat(
                        self.parent_fd,
                        self.dir_name.as_ptr(),
                        &mut st,
                        libc::AT_SYMLINK_NOFOLLOW,
                    )
                };
                if rc != 0 {
                    eprintln!(
                        "PrivateRoot init teardown: fstatat failed on {:?}, leaving on disk",
                        self.dir_name,
                    );
                    return;
                }
                if (st.st_dev as u64) != dev || (st.st_ino as u64) != ino {
                    eprintln!(
                        "PrivateRoot init teardown: identity mismatch on {:?}, leaving on disk",
                        self.dir_name,
                    );
                    return;
                }
                // SAFETY: fd is open, cstr is NUL-terminated.
                unsafe {
                    libc::unlinkat(self.parent_fd, self.dir_name.as_ptr(), libc::AT_REMOVEDIR);
                }
            }
        }
    }
}

/// An inode-pinned private directory. `fd` anchors the directory
/// inode across the fixture's lifetime so an unlinkat teardown can
/// still compare the entry's `(dev, ino)` against what we captured
/// at construction — a racer that unlinks our directory and drops a
/// new one under the same name cannot trick teardown into removing
/// the impostor. `parent_fd` + `dir_name` carry the `*at` arguments
/// we need for identity-locked cleanup.
pub(super) struct PrivateRoot {
    path: PathBuf,
    fd: RawFd,
    parent_fd: RawFd,
    dir_name: CString,
    dev: u64,
    ino: u64,
}

impl PrivateRoot {
    /// Builds a fresh `0o700` private root under the canonicalised
    /// system temp dir.
    pub(super) fn new(label: &str) -> Self {
        let base = std::fs::canonicalize(std::env::temp_dir()).expect("canonicalize temp dir");
        Self::new_in(&base, label)
    }

    /// Builds a fresh `0o700` private root inside `parent`. A
    /// restrictive caller umask only *clears* permission bits, so the
    /// explicit `fchmod` to `0o700` at the end lands at exactly
    /// `0o700`; a setgid `0o2770` layout on the parent that would
    /// inherit the setgid bit on the child is stripped off at the
    /// same step and the recheck confirms it.
    pub(super) fn new_in(parent: &Path, label: &str) -> Self {
        let parent_cstr = CString::new(parent.to_str().unwrap()).unwrap();
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: parent_cstr is NUL-terminated.
        let parent_fd = unsafe { libc::open(parent_cstr.as_ptr(), flags) };
        if parent_fd < 0 {
            panic!(
                "open parent {parent:?}: {}",
                std::io::Error::last_os_error()
            );
        }
        // SAFETY: `getpid` is always safe.
        let pid = unsafe { libc::getpid() };
        for _ in 0..64 {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.subsec_nanos())
                .unwrap_or(0);
            let seq = PRIV_COUNTER.fetch_add(1, Ordering::Relaxed);
            let name = format!("tyfmt-{label}-{pid}-{nanos}-{seq}");
            let name_cstr = CString::new(name.clone()).unwrap();
            // SAFETY: name_cstr is NUL-terminated, parent_fd is open.
            let rc = unsafe { libc::mkdirat(parent_fd, name_cstr.as_ptr(), 0o700) };
            if rc == 0 {
                return Self::lock_from(parent, parent_fd, name_cstr, name);
            }
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EEXIST) {
                continue;
            }
            unsafe {
                libc::close(parent_fd);
            }
            panic!("mkdirat {name:?}: {e}");
        }
        unsafe {
            libc::close(parent_fd);
        }
        panic!("no free PrivateRoot name after 64 tries");
    }

    fn lock_from(parent: &Path, parent_fd: RawFd, name_cstr: CString, name: String) -> Self {
        let path = parent.join(&name);
        let mut init_guard = InitGuard::new(parent_fd, name_cstr.clone());
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: parent_fd open, name_cstr NUL-terminated.
        let fd = unsafe { libc::openat(parent_fd, name_cstr.as_ptr(), flags) };
        if fd < 0 {
            panic!("openat {path:?}: {}", std::io::Error::last_os_error());
        }
        // SAFETY: zero-init stat is valid.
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
        // Identity is now confirmed; arm identity-locked teardown.
        let dev = st.st_dev as u64;
        let ino = st.st_ino as u64;
        init_guard.record_ident(dev, ino);
        // Normalise to a pure 0o700 and verify through a re-fstat.
        if unsafe { libc::fchmod(fd, 0o700) } != 0 {
            let e = std::io::Error::last_os_error();
            unsafe { libc::close(fd) };
            panic!("fchmod root_fd 0o700: {e}");
        }
        // SAFETY: zero-init stat is valid.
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
        init_guard.disarm();
        Self {
            path,
            fd,
            parent_fd,
            dir_name: name_cstr,
            dev,
            ino,
        }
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
        // Restore full owner access on the pinned fd so the
        // *at-driven teardown can descend, then recursively clean
        // via `openat` so no path lookup can be raced.
        unsafe { libc::fchmod(self.fd, 0o700) };
        cleanup_dir_contents_at(self.fd);
        // Only remove the top-level entry when its (dev, ino) still
        // matches what we captured — otherwise a racer swapped the
        // directory and we must leave their impostor alone.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::fstatat(
                self.parent_fd,
                self.dir_name.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc == 0 && (st.st_dev as u64) == self.dev && (st.st_ino as u64) == self.ino {
            unsafe {
                libc::unlinkat(self.parent_fd, self.dir_name.as_ptr(), libc::AT_REMOVEDIR);
            }
        } else {
            eprintln!(
                "PrivateRoot teardown: identity mismatch on {:?}, leaving impostor on disk",
                self.dir_name,
            );
        }
        if self.fd >= 0 {
            unsafe { libc::close(self.fd) };
        }
        if self.parent_fd >= 0 {
            unsafe { libc::close(self.parent_fd) };
        }
    }
}

/// Recursively unlinks every entry under `dir_fd` via `*at` syscalls.
/// Each sub-directory is reopened through `openat(O_DIRECTORY |
/// O_NOFOLLOW | O_CLOEXEC)` and `fchmod`ed to `0o700` before its
/// contents are swept — a child that a test left at a tighter mode
/// (e.g. `0o555`) still cleans up without following any path.
fn cleanup_dir_contents_at(dir_fd: RawFd) {
    // Duplicate the directory fd so a fresh one can back `fdopendir`
    // without taking ownership away from the caller.
    let dup = unsafe { libc::dup(dir_fd) };
    if dup < 0 {
        return;
    }
    // SAFETY: `dup` is a fresh fd we just opened; `fdopendir` adopts it.
    let dirp = unsafe { libc::fdopendir(dup) };
    if dirp.is_null() {
        unsafe { libc::close(dup) };
        return;
    }
    loop {
        // SAFETY: `dirp` is a valid DIR*.
        let ent = unsafe { libc::readdir(dirp) };
        if ent.is_null() {
            break;
        }
        // SAFETY: `ent` is a valid dirent pointer while we hold `dirp`.
        let name_ptr = unsafe { (*ent).d_name.as_ptr() };
        // SAFETY: the dirent name is NUL-terminated.
        let name = unsafe { std::ffi::CStr::from_ptr(name_ptr) };
        let bytes = name.to_bytes();
        if bytes == b"." || bytes == b".." {
            continue;
        }
        let name_cstr = CString::new(bytes).unwrap();
        // SAFETY: zero-init stat is valid.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::fstatat(
                dir_fd,
                name_cstr.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc != 0 {
            continue;
        }
        if (st.st_mode & libc::S_IFMT) == libc::S_IFDIR {
            let child_flags =
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
            // SAFETY: args valid.
            let child_fd = unsafe { libc::openat(dir_fd, name_cstr.as_ptr(), child_flags) };
            if child_fd >= 0 {
                unsafe { libc::fchmod(child_fd, 0o700) };
                cleanup_dir_contents_at(child_fd);
                unsafe { libc::close(child_fd) };
            }
            unsafe { libc::unlinkat(dir_fd, name_cstr.as_ptr(), libc::AT_REMOVEDIR) };
        } else {
            unsafe { libc::unlinkat(dir_fd, name_cstr.as_ptr(), 0) };
        }
    }
    unsafe { libc::closedir(dirp) };
}

/// Inline smoke-assertion that `PrivateRoot::new_in` still produces
/// a normalised `0o700` child even when the parent is a setgid
/// `0o2775` directory. Call this from a root-only registered test.
pub(super) fn verify_private_root_normalises_setgid_parent(parent: &Path) {
    let got_parent = std::fs::metadata(parent).unwrap().mode() & 0o7777;
    if got_parent & 0o2000 == 0 {
        return;
    }
    let pr = PrivateRoot::new_in(parent, "nested-check");
    let got = std::fs::metadata(pr.path()).unwrap().mode() & 0o7777;
    assert_eq!(got, 0o700, "nested private root must be 0o700, got {got:o}");
}

/// Inline smoke-assertion for the identity-locked teardown: after a
/// PrivateRoot is built, swap the entry on disk for a different
/// directory inode and call `drop`. The fixture must detect the
/// `(dev, ino)` mismatch and leave the impostor untouched.
pub(super) fn verify_private_root_impostor_survives_drop() {
    let base = std::fs::canonicalize(std::env::temp_dir()).expect("canonicalize temp dir");
    let pr = PrivateRoot::new_in(&base, "impostor-check");
    let path = pr.path().to_path_buf();
    // Remove the fixture's directory entry on disk and plant an
    // impostor with the same visible name but a new `(dev, ino)`.
    unsafe {
        libc::unlinkat(pr.parent_fd, pr.dir_name.as_ptr(), libc::AT_REMOVEDIR);
    }
    std::fs::create_dir(&path).expect("plant impostor");
    let marker = path.join("marker");
    std::fs::write(&marker, b"impostor\n").expect("write marker");
    let impostor_meta = std::fs::metadata(&path).expect("stat impostor");
    let impostor_dev = impostor_meta.dev();
    let impostor_ino = impostor_meta.ino();
    assert!(
        impostor_dev != pr.dev || impostor_ino != pr.ino,
        "impostor must have a different (dev, ino)",
    );
    // Let the PrivateRoot drop run: identity check should refuse to
    // unlink.
    drop(pr);
    // Impostor must still be on disk with its marker intact.
    assert!(path.exists(), "impostor directory must survive the Drop");
    let got = std::fs::read(&marker).expect("marker still readable");
    assert_eq!(got, b"impostor\n", "impostor marker bytes mismatch");
    // Clean up the impostor ourselves (not through the fixture).
    std::fs::remove_dir_all(&path).ok();
}
