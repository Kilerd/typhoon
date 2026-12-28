//! `PrivateRoot`: a RAII fixture that creates a `0o700` scratch
//! directory, pins its inode through an `OwnedFd` on the created
//! directory, and performs the whole teardown through `*at` syscalls
//! anchored on a held-open parent-directory fd.
//!
//! Scope of what the identity check protects:
//!
//! * The parent path the caller supplies is treated as **trusted**:
//!   the fixture assumes no untrusted principal can rename or swap
//!   the parent directory itself out from under the held-open
//!   parent fd.
//! * The `OwnedFd` on the created directory stays alive for the
//!   fixture's whole lifetime, so even after a racer unlinks the
//!   directory entry the kernel cannot reuse the pinned inode
//!   under us.
//! * Every path lookup inside the fixture (`openat`, `fstatat`,
//!   `unlinkat`) resolves a single entry name relative to an
//!   already-opened directory fd and refuses to descend through a
//!   symlink at that final component. This rules out redirection by
//!   a planted symlink without committing to a particular errno —
//!   different kernels and libc wrappers surface the refusal
//!   differently.
//! * The top-level teardown is still two separate syscalls
//!   (`fstatat` then `unlinkat`) under the pinned parent fd; a
//!   racer that swaps the entry between those two calls could in
//!   principle cause `unlinkat` to act on a different entry. The
//!   identity-reverify check only catches a visible substitution
//!   that persists through the `fstatat`.

use std::ffi::CString;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static PRIV_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Diagnostic logger that never panics — a `Drop` path running
/// during stack unwinding must not trigger a second panic. The
/// stdlib's default `eprintln!` can panic when `Stderr` has already
/// been dropped by the process shutdown logic, which happens in
/// exactly the scenarios these diagnostics exist for.
fn warn_no_panic(msg: &str) {
    use std::io::Write;
    let _ = writeln!(std::io::stderr().lock(), "{msg}");
}

#[cfg(target_os = "linux")]
unsafe fn set_errno(v: libc::c_int) {
    // SAFETY: `__errno_location` returns a thread-local pointer the
    // libc guarantees is writable.
    unsafe { *libc::__errno_location() = v };
}
#[cfg(target_os = "macos")]
unsafe fn set_errno(v: libc::c_int) {
    // SAFETY: `__error` returns a thread-local pointer the libc
    // guarantees is writable.
    unsafe { *libc::__error() = v };
}

fn open_dir_fd(path_cstr: &CString, context: &str) -> OwnedFd {
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: `path_cstr` is NUL-terminated.
    let fd = unsafe { libc::open(path_cstr.as_ptr(), flags) };
    if fd < 0 {
        panic!("{context}: {}", std::io::Error::last_os_error());
    }
    // SAFETY: `fd` is a fresh fd we just obtained.
    unsafe { OwnedFd::from_raw_fd(fd) }
}

/// `InitGuard` carries the live fds while `PrivateRoot::new_in`
/// walks the mkdir → openat → fstat → fchmod chain. Each fd is an
/// `OwnedFd` so both close automatically on panic. `parent_fd`
/// backs the identity-locked teardown; `child_fd` keeps the inode
/// pinned through the identity capture and the `fchmod`.
///
/// `record_ident` arms a safe teardown: `Drop` only `unlinkat`s the
/// directory when the current `fstatat` still matches the recorded
/// `(dev, ino)`. A guard that `drop`s before `record_ident` leaves
/// the directory on disk with a warning instead of removing it by
/// name.
struct InitGuard {
    parent_fd: Option<OwnedFd>,
    child_fd: Option<OwnedFd>,
    dir_name: CString,
    verified_ident: Option<(u64, u64)>,
    armed: bool,
}

impl InitGuard {
    fn new(parent_fd: OwnedFd, dir_name: CString) -> Self {
        Self {
            parent_fd: Some(parent_fd),
            child_fd: None,
            dir_name,
            verified_ident: None,
            armed: true,
        }
    }

    fn record_ident(&mut self, child_fd: OwnedFd, dev: u64, ino: u64) {
        self.child_fd = Some(child_fd);
        self.verified_ident = Some((dev, ino));
    }

    fn disarm(mut self) -> (OwnedFd, OwnedFd) {
        self.armed = false;
        let parent = self
            .parent_fd
            .take()
            .expect("parent_fd must be present until disarm");
        let child = self
            .child_fd
            .take()
            .expect("child_fd must be recorded before disarm");
        (parent, child)
    }
}

impl Drop for InitGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        match self.verified_ident {
            None => {
                warn_no_panic(&format!(
                    "PrivateRoot init failed before identity capture — leaving {:?} on disk",
                    self.dir_name,
                ));
                // Both OwnedFds close via their own Drop below.
            }
            Some((dev, ino)) => {
                if let Some(parent_fd) = &self.parent_fd {
                    // SAFETY: zero-init stat is valid.
                    let mut st: libc::stat = unsafe { std::mem::zeroed() };
                    // SAFETY: parent_fd open, dir_name NUL-terminated.
                    let rc = unsafe {
                        libc::fstatat(
                            parent_fd.as_raw_fd(),
                            self.dir_name.as_ptr(),
                            &mut st,
                            libc::AT_SYMLINK_NOFOLLOW,
                        )
                    };
                    if rc != 0 {
                        warn_no_panic(&format!(
                            "InitGuard teardown: fstatat on {:?} failed: {}; leaving on disk",
                            self.dir_name,
                            std::io::Error::last_os_error(),
                        ));
                        return;
                    }
                    if (st.st_dev as u64) != dev || (st.st_ino as u64) != ino {
                        warn_no_panic(&format!(
                            "InitGuard teardown: identity mismatch on {:?}; leaving impostor",
                            self.dir_name,
                        ));
                        return;
                    }
                    // Keep the child `OwnedFd` alive through `unlinkat`
                    // so the pinned inode cannot be reused mid-call;
                    // it is dropped naturally when this scope ends.
                    // SAFETY: parent_fd open, dir_name NUL-terminated.
                    let rc = unsafe {
                        libc::unlinkat(
                            parent_fd.as_raw_fd(),
                            self.dir_name.as_ptr(),
                            libc::AT_REMOVEDIR,
                        )
                    };
                    if rc != 0 {
                        warn_no_panic(&format!(
                            "InitGuard teardown: unlinkat on {:?} failed: {}",
                            self.dir_name,
                            std::io::Error::last_os_error(),
                        ));
                    }
                }
            }
        }
    }
}

/// An inode-pinned private directory. `fd` holds the directory fd
/// across the fixture's lifetime so an unlinkat teardown can still
/// compare the entry's `(dev, ino)` against what we captured at
/// construction.
pub(super) struct PrivateRoot {
    path: PathBuf,
    fd: Option<OwnedFd>,
    parent_fd: Option<OwnedFd>,
    dir_name: CString,
    dev: u64,
    ino: u64,
    cleaned: bool,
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
    /// explicit `fchmod` to `0o700` lands at exactly `0o700`; a
    /// setgid `0o2770` parent whose child would inherit the setgid
    /// bit is stripped by the same step and the recheck confirms it.
    pub(super) fn new_in(parent: &Path, label: &str) -> Self {
        let parent_cstr = CString::new(parent.to_str().unwrap()).unwrap();
        let parent_fd = open_dir_fd(&parent_cstr, &format!("open parent {parent:?}"));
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
            // SAFETY: parent_fd open, name_cstr NUL-terminated.
            let rc = unsafe { libc::mkdirat(parent_fd.as_raw_fd(), name_cstr.as_ptr(), 0o700) };
            if rc == 0 {
                return Self::lock_from(parent, parent_fd, name_cstr, name);
            }
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::EEXIST) {
                continue;
            }
            panic!("mkdirat {name:?}: {e}");
        }
        panic!("no free PrivateRoot name after 64 tries");
    }

    fn lock_from(parent: &Path, parent_fd: OwnedFd, name_cstr: CString, name: String) -> Self {
        let path = parent.join(&name);
        let mut init_guard = InitGuard::new(parent_fd, name_cstr.clone());
        let parent_raw = init_guard
            .parent_fd
            .as_ref()
            .expect("parent_fd present in fresh InitGuard")
            .as_raw_fd();
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: parent_fd open, name_cstr NUL-terminated.
        let child_raw = unsafe { libc::openat(parent_raw, name_cstr.as_ptr(), flags) };
        if child_raw < 0 {
            panic!("openat {path:?}: {}", std::io::Error::last_os_error());
        }
        // SAFETY: `child_raw` is a fresh fd we just obtained.
        let child_fd = unsafe { OwnedFd::from_raw_fd(child_raw) };
        // SAFETY: zero-init stat is valid.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(child_fd.as_raw_fd(), &mut st) } != 0 {
            panic!("fstat root_fd: {}", std::io::Error::last_os_error());
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
            panic!("private root is not a directory");
        }
        // SAFETY: `geteuid` is always safe.
        let euid = unsafe { libc::geteuid() };
        if st.st_uid != euid {
            panic!("private root owner mismatch: uid={} euid={euid}", st.st_uid);
        }
        if (st.st_mode & 0o077) != 0 {
            panic!(
                "private root has world-accessible bits: mode={:o}",
                st.st_mode & 0o7777,
            );
        }
        // Identity now confirmed — arm identity-locked teardown and
        // stash the child fd inside the guard so a later panic keeps
        // the inode pinned through unlinkat.
        let dev = st.st_dev as u64;
        let ino = st.st_ino as u64;
        init_guard.record_ident(child_fd, dev, ino);
        // Normalise to a pure 0o700 via the pinned fd.
        let pinned_raw = init_guard
            .child_fd
            .as_ref()
            .expect("child_fd stashed")
            .as_raw_fd();
        if unsafe { libc::fchmod(pinned_raw, 0o700) } != 0 {
            panic!("fchmod root_fd 0o700: {}", std::io::Error::last_os_error());
        }
        // SAFETY: zero-init stat is valid.
        let mut st2: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(pinned_raw, &mut st2) } != 0 {
            panic!(
                "fstat root_fd after fchmod: {}",
                std::io::Error::last_os_error(),
            );
        }
        let got = st2.st_mode & 0o7777;
        if got != 0o700 {
            panic!("private root not exactly 0o700 after fchmod: {got:o}");
        }
        let (parent_fd, child_fd) = init_guard.disarm();
        Self {
            path,
            fd: Some(child_fd),
            parent_fd: Some(parent_fd),
            dir_name: name_cstr,
            dev,
            ino,
            cleaned: false,
        }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// Final step before a non-privileged subprocess runs: open the
    /// private root up to `0o755` by `fchmod`ing the pinned fd.
    pub(super) fn open_search(&self) {
        let fd = self
            .fd
            .as_ref()
            .expect("PrivateRoot.fd present before open_search");
        if unsafe { libc::fchmod(fd.as_raw_fd(), 0o755) } != 0 {
            panic!("fchmod root_fd 0o755: {}", std::io::Error::last_os_error());
        }
    }

    /// Explicit identity-locked teardown. Callers should prefer this
    /// over relying on `Drop` so a cleanup failure surfaces as a
    /// panic rather than being swallowed on stack unwinding.
    pub(super) fn cleanup(mut self) -> Result<(), String> {
        let r = self.cleanup_inner();
        self.cleaned = true;
        r
    }

    fn cleanup_inner(&mut self) -> Result<(), String> {
        let fd = match self.fd.take() {
            Some(f) => f,
            None => return Ok(()),
        };
        let parent_fd = match self.parent_fd.take() {
            Some(f) => f,
            None => return Ok(()),
        };
        // Restore full owner access on the pinned fd so the
        // *at-driven sweep can descend, then recursively clean.
        if unsafe { libc::fchmod(fd.as_raw_fd(), 0o700) } != 0 {
            return Err(format!(
                "fchmod root 0o700: {}",
                std::io::Error::last_os_error(),
            ));
        }
        cleanup_dir_contents_at(fd.as_raw_fd())?;
        // Keep `fd` alive through the identity-verified `unlinkat`:
        // the pinned inode cannot be reused mid-syscall while the
        // `OwnedFd` still holds it open, and it's dropped naturally
        // at the end of this function.
        // SAFETY: zero-init stat is valid.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            libc::fstatat(
                parent_fd.as_raw_fd(),
                self.dir_name.as_ptr(),
                &mut st,
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if rc != 0 {
            return Err(format!(
                "fstatat on {:?}: {}",
                self.dir_name,
                std::io::Error::last_os_error(),
            ));
        }
        if (st.st_dev as u64) != self.dev || (st.st_ino as u64) != self.ino {
            return Err(format!(
                "identity mismatch on {:?}; leaving impostor on disk",
                self.dir_name,
            ));
        }
        let rc = unsafe {
            libc::unlinkat(
                parent_fd.as_raw_fd(),
                self.dir_name.as_ptr(),
                libc::AT_REMOVEDIR,
            )
        };
        if rc != 0 {
            return Err(format!(
                "unlinkat on {:?}: {}",
                self.dir_name,
                std::io::Error::last_os_error(),
            ));
        }
        Ok(())
    }
}

impl Drop for PrivateRoot {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        if let Err(e) = self.cleanup_inner() {
            warn_no_panic(&format!("PrivateRoot Drop fallback: {e}"));
        }
    }
}

/// Recursively unlinks every entry under `dir_fd` through `*at`
/// syscalls. Each sub-directory is reopened through `openat(O_DIRECTORY
/// | O_NOFOLLOW | O_CLOEXEC)` and `fchmod`ed to `0o700` before its
/// contents are swept; the first syscall failure propagates upward
/// with the operation name and the entry at fault so the caller can
/// surface a concrete reason instead of silently swallowing it.
fn cleanup_dir_contents_at(dir_fd: std::os::fd::RawFd) -> Result<(), String> {
    // SAFETY: `dir_fd` is an open directory fd.
    let dup = unsafe { libc::dup(dir_fd) };
    if dup < 0 {
        return Err(format!("dup dir fd: {}", std::io::Error::last_os_error()));
    }
    // SAFETY: `dup` is a fresh fd we just obtained; `fdopendir` adopts it.
    let dirp = unsafe { libc::fdopendir(dup) };
    if dirp.is_null() {
        let e = std::io::Error::last_os_error();
        unsafe { libc::close(dup) };
        return Err(format!("fdopendir: {e}"));
    }
    let sweep_res = sweep_loop(dir_fd, dirp);
    // SAFETY: `dirp` is a valid DIR* we just finished iterating.
    let close_rc = unsafe { libc::closedir(dirp) };
    if close_rc != 0 {
        let e = std::io::Error::last_os_error();
        // Keep a pre-existing sweep error as the primary cause; only
        // surface the closedir error when sweep itself succeeded.
        return match sweep_res {
            Ok(()) => Err(format!("closedir: {e}")),
            Err(prior) => Err(prior),
        };
    }
    sweep_res
}

fn sweep_loop(dir_fd: std::os::fd::RawFd, dirp: *mut libc::DIR) -> Result<(), String> {
    loop {
        // Reset errno so a null `readdir` return can be classified as
        // EOF (errno still 0) vs a real error (errno > 0).
        unsafe { set_errno(0) };
        // SAFETY: `dirp` is a valid DIR*.
        let ent = unsafe { libc::readdir(dirp) };
        if ent.is_null() {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(0) {
                return Ok(());
            }
            return Err(format!("readdir: {e}"));
        }
        // Avoid taking a reference to the flexible-array-member
        // `d_name` directly — raw-pointer cast keeps the lifetime
        // short and sidesteps UB from a trailing-field borrow.
        let name_ptr = unsafe { (&raw const (*ent).d_name).cast::<libc::c_char>() };
        // SAFETY: the dirent name is NUL-terminated.
        let name_bytes = unsafe { std::ffi::CStr::from_ptr(name_ptr) }.to_bytes();
        if name_bytes == b"." || name_bytes == b".." {
            continue;
        }
        let name_cstr =
            CString::new(name_bytes).map_err(|e| format!("CString from d_name: {e}"))?;
        let name_display = String::from_utf8_lossy(name_bytes).into_owned();
        sweep_entry(dir_fd, &name_cstr, &name_display)?;
    }
}

fn sweep_entry(
    dir_fd: std::os::fd::RawFd,
    name_cstr: &CString,
    name_display: &str,
) -> Result<(), String> {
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
        return Err(format!(
            "fstatat {name_display:?}: {}",
            std::io::Error::last_os_error(),
        ));
    }
    if (st.st_mode & libc::S_IFMT) == libc::S_IFDIR {
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: valid args.
        let child_raw = unsafe { libc::openat(dir_fd, name_cstr.as_ptr(), flags) };
        if child_raw < 0 {
            return Err(format!(
                "openat {name_display:?}: {}",
                std::io::Error::last_os_error(),
            ));
        }
        // SAFETY: fresh fd we just opened.
        let child_fd = unsafe { OwnedFd::from_raw_fd(child_raw) };
        if unsafe { libc::fchmod(child_fd.as_raw_fd(), 0o700) } != 0 {
            return Err(format!(
                "fchmod {name_display:?}: {}",
                std::io::Error::last_os_error(),
            ));
        }
        cleanup_dir_contents_at(child_fd.as_raw_fd())
            .map_err(|e| format!("sweep {name_display:?}: {e}"))?;
        drop(child_fd);
        let rc = unsafe { libc::unlinkat(dir_fd, name_cstr.as_ptr(), libc::AT_REMOVEDIR) };
        if rc != 0 {
            return Err(format!(
                "unlinkat dir {name_display:?}: {}",
                std::io::Error::last_os_error(),
            ));
        }
    } else {
        let rc = unsafe { libc::unlinkat(dir_fd, name_cstr.as_ptr(), 0) };
        if rc != 0 {
            return Err(format!(
                "unlinkat {name_display:?}: {}",
                std::io::Error::last_os_error(),
            ));
        }
    }
    Ok(())
}

/// Smoke assertion that `PrivateRoot::new_in` normalises a setgid
/// `0o2775` parent to a pure `0o700` child with no setgid drift.
pub(super) fn verify_private_root_normalises_setgid_parent(parent: &Path) {
    let got_parent = std::fs::metadata(parent).unwrap().mode() & 0o7777;
    if got_parent & 0o2000 == 0 {
        return;
    }
    let pr = PrivateRoot::new_in(parent, "nested-check");
    let got = std::fs::metadata(pr.path()).unwrap().mode() & 0o7777;
    assert_eq!(got, 0o700, "nested private root must be 0o700, got {got:o}");
    pr.cleanup().expect("clean nested PrivateRoot");
}

/// Smoke assertions for the identity-locked teardown, all run inside
/// a single outer `PrivateRoot` so no scratch state ever leaks into
/// the raw temp dir:
///   1. **Positive control** — a normal `PrivateRoot.cleanup()`
///      removes the directory when the identity still matches.
///   2. **Negative control** — a byte-equivalent empty impostor
///      swapped under the same name is observed through an explicit
///      `victim.cleanup()` call, which must surface the identity
///      mismatch. The impostor is an empty directory (no marker
///      file) so the inode-mismatch branch is the only reason
///      `unlinkat` would refuse.
///   3. **Drop-fallback positive control** — an independent fixture
///      that is only `drop(dropped)`-ed (never `cleanup()`-ed)
///      follows right after and verifies the `Drop` path removes
///      the directory the same way `cleanup()` would.
pub(super) fn verify_private_root_impostor_survives_drop() {
    let outer = PrivateRoot::new("priv-impostor-host");

    // Positive control #1: `cleanup()` on a normal fixture removes
    // the directory and its visible entry.
    let normal = PrivateRoot::new_in(outer.path(), "normal");
    let normal_path = normal.path().to_path_buf();
    normal.cleanup().expect("clean normal");
    let err = std::fs::symlink_metadata(&normal_path).unwrap_err();
    assert_eq!(
        err.kind(),
        std::io::ErrorKind::NotFound,
        "clean normal PrivateRoot must leave no entry behind: {err:?}",
    );

    // Negative control: a byte-equivalent empty impostor swapped
    // under the fixture's visible name. Rename the real directory
    // aside first (so the fixture's fd still points at a valid
    // directory that the pre-unlinkat sweep can descend through),
    // then plant an empty `0o700` directory at the original name.
    // `victim.cleanup()` must fail at the identity-reverify step.
    let victim = PrivateRoot::new_in(outer.path(), "victim");
    let victim_path = victim.path().to_path_buf();
    let moved_path = outer.path().join("victim-moved");
    std::fs::rename(&victim_path, &moved_path).expect("rename victim aside");
    let vp_cstr = CString::new(victim_path.to_str().unwrap()).unwrap();
    // SAFETY: `vp_cstr` is NUL-terminated.
    let rc = unsafe { libc::mkdir(vp_cstr.as_ptr(), 0o700) };
    assert_eq!(rc, 0, "mkdir impostor: {}", std::io::Error::last_os_error());
    let md = std::fs::symlink_metadata(&victim_path).expect("stat impostor");
    let imp_dev = md.dev();
    let imp_ino = md.ino();
    let err = victim.cleanup().expect_err("impostor must refuse cleanup");
    assert!(
        err.contains("identity mismatch"),
        "cleanup error must carry 'identity mismatch', got {err:?}",
    );
    let md2 = std::fs::symlink_metadata(&victim_path).expect("impostor survives");
    assert!(
        md2.file_type().is_dir(),
        "impostor must still be a directory, got {md2:?}",
    );
    assert_eq!(md2.dev(), imp_dev, "impostor dev stable");
    assert_eq!(md2.ino(), imp_ino, "impostor ino stable");
    std::fs::remove_dir(&victim_path).expect("clean impostor");
    std::fs::remove_dir(&moved_path).expect("clean moved victim");

    // Positive control #2: Drop-fallback on an un-cleaned fixture
    // removes the directory the same way `cleanup()` would.
    let dropped = PrivateRoot::new_in(outer.path(), "drop-fallback");
    let dropped_path = dropped.path().to_path_buf();
    drop(dropped);
    let err = std::fs::symlink_metadata(&dropped_path).unwrap_err();
    assert_eq!(
        err.kind(),
        std::io::ErrorKind::NotFound,
        "Drop-fallback must remove the dropped fixture: {err:?}",
    );

    outer.cleanup().expect("clean outer");
}

/// Deterministic coverage for the two `InitGuard` branches. Each
/// pass runs under a dedicated outer `PrivateRoot` so the behaviour
/// can be observed without touching the raw temp dir.
///   1. A guard that drops without `record_ident` keeps the
///      directory in place and emits a warning.
///   2. A guard that records identity then drops removes the
///      directory via the identity-locked path.
pub(super) fn verify_init_guard_behaviour() {
    verify_init_guard_without_identity_keeps_dir();
    verify_init_guard_with_identity_removes_dir();
}

fn verify_init_guard_without_identity_keeps_dir() {
    let outer = PrivateRoot::new("init-guard-no-ident");
    let outer_path = outer.path().to_path_buf();
    let parent_cstr = CString::new(outer_path.to_str().unwrap()).unwrap();
    let parent_fd = open_dir_fd(&parent_cstr, "open outer");
    let name_cstr = CString::new("unfinished").unwrap();
    // SAFETY: valid args.
    let rc = unsafe { libc::mkdirat(parent_fd.as_raw_fd(), name_cstr.as_ptr(), 0o700) };
    assert_eq!(rc, 0, "mkdirat: {}", std::io::Error::last_os_error());
    let guard = InitGuard::new(parent_fd, name_cstr.clone());
    let child_path = outer_path.join("unfinished");
    drop(guard);
    assert!(
        child_path.exists(),
        "InitGuard without identity must keep the directory on disk",
    );
    std::fs::remove_dir(&child_path).expect("manual clean");
    outer.cleanup().expect("clean outer");
}

fn verify_init_guard_with_identity_removes_dir() {
    let outer = PrivateRoot::new("init-guard-ident");
    let outer_path = outer.path().to_path_buf();
    let parent_cstr = CString::new(outer_path.to_str().unwrap()).unwrap();
    let parent_fd = open_dir_fd(&parent_cstr, "open outer");
    let name_cstr = CString::new("finished").unwrap();
    // SAFETY: valid args.
    let rc = unsafe { libc::mkdirat(parent_fd.as_raw_fd(), name_cstr.as_ptr(), 0o700) };
    assert_eq!(rc, 0, "mkdirat: {}", std::io::Error::last_os_error());
    let mut guard = InitGuard::new(parent_fd, name_cstr.clone());
    let parent_raw = guard.parent_fd.as_ref().unwrap().as_raw_fd();
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
    // SAFETY: valid args.
    let child_raw = unsafe { libc::openat(parent_raw, name_cstr.as_ptr(), flags) };
    assert!(
        child_raw >= 0,
        "openat: {}",
        std::io::Error::last_os_error()
    );
    // SAFETY: fresh fd.
    let child_fd = unsafe { OwnedFd::from_raw_fd(child_raw) };
    // SAFETY: zero-init stat is valid.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    assert_eq!(
        unsafe { libc::fstat(child_fd.as_raw_fd(), &mut st) },
        0,
        "fstat: {}",
        std::io::Error::last_os_error(),
    );
    guard.record_ident(child_fd, st.st_dev as u64, st.st_ino as u64);
    let child_path = outer_path.join("finished");
    drop(guard);
    let err = std::fs::symlink_metadata(&child_path).unwrap_err();
    assert_eq!(
        err.kind(),
        std::io::ErrorKind::NotFound,
        "InitGuard cleanup: {err:?}",
    );
    outer.cleanup().expect("clean outer");
}
