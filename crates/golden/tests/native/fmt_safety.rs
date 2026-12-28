//! Safety-related integration tests for `typhoon fmt`: symlink refusal,
//! intermediate/trailing-slash/dot-suffix symlinks, single-file staging
//! atomic rewrite, read-only/setuid/hardlink refusal, unsearchable
//! directory, non-UTF-8 directory entries, stdin NUL, root-dir refusal,
//! `/dev/full`, setgid-dir gid inheritance, search-only ancestor, and
//! restrictive-umask resilience. All tests live under the
//! canonicalised scratch root (`canon_root(&scratch)`) so macOS'
//! `/var/folders` symlink never trips the "intermediate symlink" walker
//! check, but the target-path suffix the test crafted (trailing `/`, `..`,
//! `.ty` symlink, …) is **not** canonicalised — the walker still sees it.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use super::super::compiler::{Compiler, repo_root};
use super::super::proc::{finish, give_away, spawn_with_default_signals, unprivileged};
use super::super::scratch::Scratch;
use super::super::streams::text;
use super::{
    CANONICAL, Ended, LIMIT, NEEDS_FORMAT, canon_root, chmod, command, ended, ended_stdin, read,
    utf8, write,
};

#[path = "fmt_priv_fixture.rs"]
mod priv_fixture;
use priv_fixture::{
    PrivateRoot, verify_init_guard_behaviour, verify_private_root_impostor_survives_drop,
    verify_private_root_normalises_setgid_parent,
};

pub(super) fn fmt_refuses_explicit_symbolic_link(cc: &Compiler) {
    use std::os::unix::fs::symlink;
    let dir = Scratch::new("fmt-sym-file");
    let root = canon_root(&dir);
    let real = root.join("real.ty");
    write(&real, NEEDS_FORMAT);
    let link = root.join("link.ty");
    symlink(&real, &link).expect("create a symlink");
    let out = ended(&mut command(cc, &["fmt", utf8(&link)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert!(
        out.stderr.contains("symbolic link"),
        "must say the link is refused: {}",
        out.stderr,
    );
    assert_eq!(read(&real), NEEDS_FORMAT, "the real file must be untouched");
}

pub(super) fn fmt_refuses_directory_symlink_argument(cc: &Compiler) {
    use std::os::unix::fs::symlink;
    let dir = Scratch::new("fmt-sym-dir-arg");
    let root = canon_root(&dir);
    let real_dir = root.join("real");
    std::fs::create_dir_all(&real_dir).expect("mkdir real");
    let inside = real_dir.join("inside.ty");
    write(&inside, NEEDS_FORMAT);
    let link = root.join("alias");
    symlink(&real_dir, &link).expect("create a dir symlink");
    let out = ended(&mut command(cc, &["fmt", utf8(&link)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert!(
        out.stderr.contains("symbolic link"),
        "must say the dir link is refused: {}",
        out.stderr,
    );
    assert_eq!(read(&inside), NEEDS_FORMAT);
}

pub(super) fn fmt_refuses_intermediate_symlink(cc: &Compiler) {
    // `fmt alias/x.ty` where alias→real: walking must not resolve the
    // intermediate link. The real file stays byte-for-byte.
    use std::os::unix::fs::symlink;
    let dir = Scratch::new("fmt-sym-middle");
    let root = canon_root(&dir);
    let real_dir = root.join("real");
    std::fs::create_dir_all(&real_dir).expect("mkdir real");
    let real_file = real_dir.join("x.ty");
    write(&real_file, NEEDS_FORMAT);
    let alias = root.join("alias");
    symlink(&real_dir, &alias).expect("create an alias");
    let via_alias = root.join("alias/x.ty");
    let out = ended(&mut command(cc, &["fmt", utf8(&via_alias)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert!(
        out.stderr.contains("symbolic link"),
        "must report middle link: {}",
        out.stderr,
    );
    assert_eq!(
        read(&real_file),
        NEEDS_FORMAT,
        "intermediate-link resolution must not rewrite the target",
    );
}

pub(super) fn fmt_refuses_trailing_slash_symlink(cc: &Compiler) {
    use std::os::unix::fs::symlink;
    let dir = Scratch::new("fmt-sym-trail");
    let root = canon_root(&dir);
    let real_dir = root.join("real");
    std::fs::create_dir_all(&real_dir).expect("mkdir real");
    write(&real_dir.join("x.ty"), NEEDS_FORMAT);
    let alias = root.join("alias");
    symlink(&real_dir, &alias).expect("alias");
    // The trailing-slash form `alias/` would normally resolve the link;
    // the formatter must refuse it just as it refuses `alias`.
    let mut spelling = PathBuf::from(utf8(&alias));
    spelling.push(""); // append '/'
    let out = ended(&mut command(cc, &["fmt", utf8(&spelling)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert!(
        out.stderr.contains("symbolic link"),
        "trailing-slash symlink must be refused: {}",
        out.stderr,
    );
}

pub(super) fn fmt_refuses_dot_suffix_symlink(cc: &Compiler) {
    use std::os::unix::fs::symlink;
    let dir = Scratch::new("fmt-sym-dot");
    let root = canon_root(&dir);
    let real_dir = root.join("real");
    std::fs::create_dir_all(&real_dir).expect("mkdir real");
    write(&real_dir.join("x.ty"), NEEDS_FORMAT);
    let alias = root.join("alias");
    symlink(&real_dir, &alias).expect("alias");
    let via_dot = root.join("alias").join(".");
    let out = ended(&mut command(cc, &["fmt", utf8(&via_dot)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert!(
        out.stderr.contains("symbolic link"),
        "`alias/.` must be refused: {}",
        out.stderr,
    );
}

pub(super) fn fmt_skips_symlink_inside_directory(cc: &Compiler) {
    use std::os::unix::fs::symlink;
    let dir = Scratch::new("fmt-sym-dir");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
    write(&a, NEEDS_FORMAT);
    // A symlink to a file outside the tree: if the walker followed it,
    // the outside file would be rewritten. The walker must skip it.
    let outside = Scratch::new("fmt-sym-outside");
    let target = outside.join("outside.ty");
    write(&target, NEEDS_FORMAT);
    let inside = root.join("outside.ty");
    symlink(&target, &inside).expect("link into the scanned tree");
    // A symlink loop up one directory: if the walker followed it,
    // the run would never end.
    let loop_name = root.join("loop");
    symlink(root.as_path(), &loop_name).expect("link forming a loop");
    let out = ended(&mut command(cc, &["fmt", utf8(root.as_path())]));
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(read(&a), CANONICAL, "a.ty must be formatted");
    assert_eq!(
        read(&target),
        NEEDS_FORMAT,
        "the outside file must stay untouched",
    );
}

pub(super) fn fmt_atomic_write_never_truncates_on_failure(cc: &Compiler) {
    // Two runs with the *same* unprivileged identity:
    //   1. With the parent writable, `fmt --check a.ty` must return
    //      exit 1, list `a.ty` on stdout and leave stderr empty — a
    //      baseline proving the user can resolve and read the file
    //      through the DAC path.
    //   2. After `chmod(parent, 0o555)`, `fmt a.ty` must return
    //      exit 1, empty stdout, and stderr naming the target and
    //      `permission denied` / `cannot format`.
    let dir = Scratch::new("fmt-readonly");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
    write(&a, NEEDS_FORMAT);
    give_away(root.as_path());
    give_away(&a);
    // Baseline run: parent still writable, --check surfaces the file.
    let mut b = command(cc, &["fmt", "--check", utf8(&a)]);
    unprivileged(&mut b);
    let baseline = ended(&mut b);
    assert_eq!(
        baseline.code, 1,
        "baseline --check must flag the non-canonical file: stderr={}",
        baseline.stderr,
    );
    let path_token = utf8(&a).to_string();
    assert!(
        baseline.stdout.contains(&path_token),
        "baseline --check stdout must name the file: {}",
        baseline.stdout,
    );
    assert_eq!(
        baseline.stderr, "",
        "baseline --check must have an empty stderr: {}",
        baseline.stderr,
    );
    // Now lock the parent down and try to rewrite in place.
    let perms_before = std::fs::metadata(root.as_path()).unwrap().permissions();
    chmod(root.as_path(), 0o555);
    let mut c = command(cc, &["fmt", utf8(&a)]);
    unprivileged(&mut c);
    let out = ended(&mut c);
    std::fs::set_permissions(root.as_path(), perms_before).expect("restore");
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert_eq!(
        out.stdout, "",
        "a refused rewrite must not publish stdout output: {}",
        out.stdout,
    );
    assert!(
        out.stderr.contains(&path_token) && out.stderr.contains("cannot format"),
        "stderr must name the target file and `cannot format`: {}",
        out.stderr,
    );
    assert!(
        out.stderr.contains("permission denied") || out.stderr.contains("not writable"),
        "stderr must name the write-permission problem: {}",
        out.stderr,
    );
    assert_eq!(
        read(&a),
        NEEDS_FORMAT,
        "a failed atomic write must not touch the original bytes",
    );
}

pub(super) fn fmt_refuses_read_only_file(cc: &Compiler) {
    // A 0o444 source file inside a writable directory must be refused
    // even when the parent is writable. Root bypasses the DAC permission
    // check, so hand the fixture over to the unprivileged user and run
    // the child under it: the 0o444 mode then genuinely refuses the open.
    let dir = Scratch::new("fmt-ro-file");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
    write(&a, NEEDS_FORMAT);
    give_away(root.as_path());
    give_away(&a);
    chmod(&a, 0o444);
    let mut c = command(cc, &["fmt", utf8(&a)]);
    unprivileged(&mut c);
    let out = ended(&mut c);
    chmod(&a, 0o644);
    assert_eq!(
        out.code, 1,
        "a 0o444 file must be refused; stderr={}",
        out.stderr,
    );
    assert!(
        out.stderr.contains("file is not writable"),
        "stderr must name the read-only refusal: {}",
        out.stderr,
    );
    assert_eq!(
        read(&a),
        NEEDS_FORMAT,
        "a read-only file must stay byte-for-byte",
    );
}

pub(super) fn fmt_root_refuses_read_only_file(cc: &Compiler) {
    // Running the subcommand *as* the owner (euid-match + mode 0o444
    // triggers the runtime's `orig_mode & 0o222 == 0` branch) means the
    // in-runtime check carries the refusal even when the kernel's DAC
    // would pass the open. Without this test, root would silently
    // rewrite a 0o444 file through the open fd. Only exercised under
    // root; in a non-root test run the branch is covered by the
    // sibling case above.
    if !is_root_here() {
        return;
    }
    let dir = Scratch::new("fmt-ro-root");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
    write(&a, NEEDS_FORMAT);
    chmod(&a, 0o444);
    let out = ended(&mut command(cc, &["fmt", utf8(&a)]));
    chmod(&a, 0o644);
    assert_eq!(
        out.code, 1,
        "root must refuse a 0o444 file; stderr={}",
        out.stderr,
    );
    assert!(
        out.stderr.contains("not writable") || out.stderr.contains("read-only"),
        "stderr must name the read-only refusal: {}",
        out.stderr,
    );
    assert_eq!(
        read(&a),
        NEEDS_FORMAT,
        "a read-only file must stay byte-for-byte",
    );
}

fn is_root_here() -> bool {
    // SAFETY: `geteuid` has no preconditions.
    unsafe { libc::geteuid() == 0 }
}

pub(super) fn fmt_unprivileged_preserves_non_supplementary_gid_in_setgid_dir(cc: &Compiler) {
    // Under root, build a setgid directory owned by `65534:0` (the
    // unprivileged user `nobody`, but with the privileged group `0`
    // as its gid). Create `a.ty` owned by the same `(65534, 0)`.
    // Running `typhoon fmt a.ty` with `unprivileged()` (effective
    // `65534:65534`, where `0` is *not* a supplementary group) must
    // succeed: the new staging file auto-inherits the parent's gid
    // `0` at `openat(O_CREAT)` time, no `fchown` round-trip runs,
    // and the publish keeps `uid == 65534 && gid == 0`.
    if !is_root_here() {
        return;
    }
    // `PrivateRoot` holds a pinned `root_fd` and keeps the directory
    // at an explicit 0o700 (clearing a tmp dir's setgid bits and any
    // umask drift) until the final `open_search()` fchmods the fd to
    // 0o755 — no path lookup, no in-between mode.
    let private = PrivateRoot::new("fmt-setgid-nosupp");
    let subdir = private.path().join("gated");
    std::fs::create_dir(&subdir).expect("mkdir gated");
    let a = subdir.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let ca = std::ffi::CString::new(a.to_str().unwrap()).unwrap();
    assert_eq!(
        unsafe { libc::chown(ca.as_ptr(), 65534, 0) },
        0,
        "chown a.ty"
    );
    assert_eq!(unsafe { libc::chmod(ca.as_ptr(), 0o644) }, 0, "chmod a.ty");
    // Now hand `gated` over to `65534:0` and switch it to `0o2775`
    // (setgid). The leaf file is already set up with its final mode.
    let cp = std::ffi::CString::new(subdir.to_str().unwrap()).unwrap();
    assert_eq!(
        unsafe { libc::chown(cp.as_ptr(), 65534, 0) },
        0,
        "chown gated",
    );
    assert_eq!(
        unsafe { libc::chmod(cp.as_ptr(), 0o2775) },
        0,
        "chmod gated",
    );
    let got = std::fs::metadata(&subdir).unwrap().mode() & 0o7777;
    if got & 0o2000 == 0 {
        // Some tmpfs mounts strip setgid; skip gracefully, but run
        // the fixture's explicit cleanup so the private root is not
        // left behind for Drop to best-effort tear down.
        private.cleanup().expect("cleanup private root on skip");
        return;
    }
    // While the setgid parent is live, prove PrivateRoot still
    // normalises a nested child to 0o700 with no setgid drift.
    verify_private_root_normalises_setgid_parent(&subdir);
    // Loosen the pinned root fd to 0o755 so the unprivileged
    // subprocess can descend into `priv/gated/`.
    private.open_search();
    // Confirm an unprivileged `--check` can even reach `a.ty` before
    // running the real rewrite: this catches a hostile root `umask`
    // that would otherwise mask the setgid refusal as `permission denied`.
    let mut pre = command(cc, &["fmt", "--check", utf8(&a)]);
    unprivileged(&mut pre);
    let pre_out = ended(&mut pre);
    // `--check` exits 1 when a file would reformat and 0 otherwise,
    // `a.ty` is NEEDS_FORMAT, so --check must exit 1 and list the
    // path on stdout — anything else would mean the walker could not
    // reach it.
    assert_eq!(
        pre_out.code, 1,
        "`fmt --check` must see the unformatted file: stdout {:?} stderr {:?}",
        pre_out.stdout, pre_out.stderr,
    );
    assert!(
        pre_out.stdout.contains(utf8(&a)),
        "`fmt --check` must list `{}`: stdout {:?}",
        utf8(&a),
        pre_out.stdout,
    );
    assert_eq!(
        pre_out.stderr, "",
        "`fmt --check` must have no error output: stderr {:?}",
        pre_out.stderr,
    );
    let mut c = command(cc, &["fmt", utf8(&a)]);
    unprivileged(&mut c);
    let out = ended(&mut c);
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "", "stdout must be empty: {}", out.stdout);
    assert_eq!(out.stderr, "", "stderr must be empty: {}", out.stderr);
    assert_eq!(read(&a), CANONICAL, "file must be formatted canonically");
    let md = std::fs::metadata(&a).unwrap();
    assert_eq!(md.uid(), 65534, "uid must be 65534 after publish");
    assert_eq!(
        md.gid(),
        0,
        "gid must stay 0 (non-supplementary) after publish",
    );
    assert_eq!(
        md.permissions().mode() & 0o777,
        0o644,
        "mode must be 0o644 after publish",
    );
    private.cleanup().expect("cleanup setgid private root");
}

pub(super) fn fmt_reads_through_search_only_ancestor(cc: &Compiler) {
    // Linux `O_PATH` / macOS `O_SEARCH` lets the walker descend through
    // an *ancestor* directory that is `+x -r` (`0o111`) — search-but-
    // not-read — so a file in a writable subdirectory below that
    // ancestor must still be formatted in place. Without the search-
    // only open mode the walker would have needed `O_RDONLY` on the
    // ancestor and failed with `EACCES` under an unprivileged caller.
    // The immediate parent of the file stays writable so the atomic
    // rewrite can create its staging file next to the source.
    let dir = Scratch::new("fmt-searchonly");
    let root = canon_root(&dir);
    let outer = root.join("outer");
    std::fs::create_dir(&outer).expect("create outer");
    let inner = outer.join("inner");
    std::fs::create_dir(&inner).expect("create inner");
    let a = inner.join("a.ty");
    write(&a, NEEDS_FORMAT);
    give_away(root.as_path());
    give_away(&outer);
    give_away(&inner);
    give_away(&a);
    let perms_before = std::fs::metadata(&outer).unwrap().permissions();
    // 0o111 is pure search-only: no read bit anywhere. The runtime
    // opens the ancestor with `O_PATH` on Linux and `O_SEARCH` on
    // macOS, neither of which needs `r`.
    chmod(&outer, 0o111);
    let mut c = command(cc, &["fmt", utf8(&a)]);
    unprivileged(&mut c);
    let out = ended(&mut c);
    std::fs::set_permissions(&outer, perms_before).expect("restore");
    assert_eq!(
        out.code, 0,
        "search-only ancestor must still allow rewrite: stderr={}",
        out.stderr,
    );
    assert_eq!(
        read(&a),
        CANONICAL,
        "the file must be formatted canonically",
    );
}

pub(super) fn fmt_refuses_multi_hardlinked_file(cc: &Compiler) {
    // Replacing a file with `renameat` would silently sever a hard-link
    // relationship: the formatter must refuse and leave both names intact.
    let dir = Scratch::new("fmt-hardlink");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let b = root.join("b.ty");
    std::fs::hard_link(&a, &b).expect("hard link");
    let out = ended(&mut command(cc, &["fmt", utf8(&a)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert_eq!(read(&a), NEEDS_FORMAT, "a.ty stays");
    assert_eq!(read(&b), NEEDS_FORMAT, "b.ty stays");
    let a_ino = std::fs::metadata(&a).unwrap().ino();
    let b_ino = std::fs::metadata(&b).unwrap().ino();
    assert_eq!(a_ino, b_ino, "hard link relationship must survive");
}

pub(super) fn fmt_preserves_permission_bits(cc: &Compiler) {
    // `0o600` and `0o755` must survive the atomic rewrite byte-for-byte:
    // a canonical `umask`-defaulted `fchmod` would widen `0o600` to
    // `0o644` or strip the executable bit from `0o755`.
    for &mode in &[0o600u32, 0o755u32] {
        let dir = Scratch::new("fmt-mode");
        let root = canon_root(&dir);
        let a = root.join("a.ty");
        write(&a, NEEDS_FORMAT);
        chmod(&a, mode);
        let out = ended(&mut command(cc, &["fmt", utf8(&a)]));
        assert_eq!(out.code, 0, "mode={mode:o} stderr: {}", out.stderr);
        assert_eq!(read(&a), CANONICAL, "mode={mode:o} content formatted");
        let got = std::fs::metadata(&a).unwrap().permissions().mode() & 0o7777;
        assert_eq!(got, mode, "permission bits lost: want {mode:o} got {got:o}");
    }
}

pub(super) fn fmt_stdout_write_error_is_reported(cc: &Compiler) {
    // `/dev/full` always returns `ENOSPC` on write; the formatter must
    // detect that instead of exiting `0` with the bytes silently dropped.
    if !Path::new("/dev/full").exists() {
        return;
    }
    let full = std::fs::OpenOptions::new()
        .write(true)
        .open("/dev/full")
        .expect("open /dev/full");
    let mut c = cc.command();
    c.args(["fmt", "-"]).current_dir(repo_root());
    c.env_remove("TYPHOON_TIMINGS");
    c.stdin(Stdio::piped());
    c.stdout(full);
    c.stderr(Stdio::piped());
    let mut child = spawn_with_default_signals(&mut c, None);
    let stdin_write = child.stdin.take().map(|mut s| {
        use std::io::Write;
        s.write_all(NEEDS_FORMAT.as_bytes())
    });
    let raw = finish(child, LIMIT);
    let out = Ended::of(raw);
    assert!(
        matches!(stdin_write, Some(Ok(_))),
        "the child must accept the stdin payload before failing on stdout: {stdin_write:?}",
    );
    assert_eq!(
        out.code, 1,
        "stdout write failure must be reported: stderr={}",
        out.stderr,
    );
    assert!(
        out.stderr.contains("cannot write to stdout")
            || out.stderr.contains("no space")
            || out.stderr.contains("No space"),
        "stdout write failure must emit a precise diagnostic: {}",
        out.stderr,
    );
}

pub(super) fn fmt_check_two_files_to_file_writes_both_lines(cc: &Compiler) {
    // `--check a.ty b.ty > report` must preserve both file names. The old
    // implementation reopened `/dev/stdout` with `O_TRUNC` per write and
    // left only the last line; this test pins the behaviour.
    let dir = Scratch::new("fmt-check-report");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
    let b = root.join("b.ty");
    write(&a, NEEDS_FORMAT);
    write(&b, NEEDS_FORMAT);
    let report = root.join("report");
    {
        use std::os::fd::IntoRawFd;
        let f = std::fs::File::create(&report).expect("create report");
        let mut c = cc.command();
        c.args(["fmt", "--check", utf8(&a), utf8(&b)])
            .current_dir(repo_root());
        c.env_remove("TYPHOON_TIMINGS");
        c.stdin(Stdio::null());
        c.stderr(Stdio::piped());
        let fd = f.into_raw_fd();
        // SAFETY: Stdio takes ownership of the fd.
        c.stdout(unsafe { Stdio::from_raw_fd(fd) });
        use std::os::fd::FromRawFd;
        let child = spawn_with_default_signals(&mut c, None);
        let raw = finish(child, LIMIT);
        assert_eq!(
            raw.status.code().expect("exit code"),
            1,
            "`--check` on dirty files must exit 1; stderr={}",
            text(raw.stderr),
        );
    }
    let body = std::fs::read_to_string(&report).expect("read report");
    // Byte-exact match: the subcommand writes one line per dirty file
    // in command-line order, with `\n` between and after. A `.contains`
    // check would silently accept truncation ("only b.ty made it").
    let expected = format!("{}\n{}\n", utf8(&a), utf8(&b));
    assert_eq!(body, expected, "report must list both files verbatim");
}

pub(super) fn fmt_stdout_append_preserves_prefix(cc: &Compiler) {
    // `--stdout a.ty >> log` must append; reopening `/dev/stdout` with
    // `O_TRUNC` would erase the prefix.
    let dir = Scratch::new("fmt-append");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let log = root.join("log");
    std::fs::write(&log, "existing\n").expect("seed log");
    {
        use std::os::fd::IntoRawFd;
        let f = std::fs::OpenOptions::new()
            .append(true)
            .open(&log)
            .expect("open log for append");
        let mut c = cc.command();
        c.args(["fmt", "--stdout", utf8(&a)])
            .current_dir(repo_root());
        c.env_remove("TYPHOON_TIMINGS");
        c.stdin(Stdio::null());
        c.stderr(Stdio::piped());
        let fd = f.into_raw_fd();
        use std::os::fd::FromRawFd;
        // SAFETY: Stdio takes ownership of the fd.
        c.stdout(unsafe { Stdio::from_raw_fd(fd) });
        let child = spawn_with_default_signals(&mut c, None);
        let raw = finish(child, LIMIT);
        assert_eq!(
            raw.status.code().expect("exit code"),
            0,
            "--stdout must succeed: stderr={}",
            text(raw.stderr),
        );
    }
    let body = std::fs::read_to_string(&log).expect("read log");
    // Byte-exact match: the subcommand must append the canonical
    // formatted text with no extra separator. `.starts_with`/`.ends_with`
    // would silently accept a double-newline or extra prefix bytes.
    let expected = format!("existing\n{CANONICAL}");
    assert_eq!(body, expected, "append must leave existing\\n + canonical");
}

pub(super) fn fmt_rejects_unsearchable_directory(cc: &Compiler) {
    // A directory the walker cannot enter (`+r -x`) must not falsely
    // report success: `EACCES` from `openat` surfaces as a format error.
    // The inner file is *canonical* so a false-positive formatting
    // complaint cannot mask the real `EACCES` from the walker. Running
    // as root bypasses the mode bit, so hand the fixture over to the
    // unprivileged user and launch the child under it.
    let dir = Scratch::new("fmt-noexec-dir");
    let root = canon_root(&dir);
    let inner = root.join("inner");
    std::fs::create_dir_all(&inner).expect("mkdir inner");
    let a = inner.join("a.ty");
    write(&a, CANONICAL);
    give_away(root.as_path());
    give_away(&inner);
    give_away(&a);
    chmod(&inner, 0o400);
    let mut c = command(cc, &["fmt", "--check", utf8(root.as_path())]);
    unprivileged(&mut c);
    let out = ended(&mut c);
    chmod(&inner, 0o755);
    assert_eq!(
        out.code, 1,
        "unsearchable dir must fail; stderr={}",
        out.stderr,
    );
    assert!(
        out.stdout.is_empty(),
        "an unreachable dir leaves stdout empty: stdout={:?}",
        out.stdout,
    );
    assert!(
        out.stderr.contains("permission denied") || out.stderr.contains("Permission denied"),
        "stderr must name the permission denial: {}",
        out.stderr,
    );
    assert!(
        out.stderr.contains("inner"),
        "stderr must name the unsearchable path's basename: {}",
        out.stderr,
    );
}

pub(super) fn fmt_crlf_file_round_trips(cc: &Compiler) {
    let dir = Scratch::new("fmt-crlf");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
    let crlf = "fn main() {\r\n    print(\"hi\");\r\n}\r\n";
    write(&a, crlf);
    let out = ended(&mut command(cc, &["fmt", utf8(&a)]));
    assert_eq!(out.code, 0, "stderr: {}", out.stderr);
    // After formatting the file is pure LF.
    assert_eq!(read(&a), CANONICAL, "CRLF must be normalized to LF");
    // A second pass is a no-op.
    let out2 = ended(&mut command(cc, &["fmt", utf8(&a)]));
    assert_eq!(out2.code, 0, "stderr: {}", out2.stderr);
    assert_eq!(read(&a), CANONICAL);
}

pub(super) fn fmt_unicode_filename_formats_in_place(cc: &Compiler) {
    // A non-ASCII UTF-8 filename and an emoji both survive the directory
    // walker's byte-level list parser: the `--check` report names each
    // once and an in-place format rewrites each to canonical.
    let dir = Scratch::new("fmt-unicode");
    let root = canon_root(&dir);
    let a = root.join("中.ty");
    let b = root.join("🍉.ty");
    write(&a, NEEDS_FORMAT);
    write(&b, NEEDS_FORMAT);
    let out = ended(&mut command(cc, &["fmt", "--check", utf8(&root)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert!(
        out.stdout.contains("中.ty") && out.stdout.contains("🍉.ty"),
        "report must name both unicode files:\n{}",
        out.stdout,
    );
    let out2 = ended(&mut command(cc, &["fmt", utf8(&root)]));
    assert_eq!(out2.code, 0, "stderr: {}", out2.stderr);
    assert_eq!(read(&a), CANONICAL, "中.ty must be formatted");
    assert_eq!(read(&b), CANONICAL, "🍉.ty must be formatted");
}

pub(super) fn fmt_non_utf8_filename_in_directory_rejected(cc: &Compiler) {
    // A file whose name is not valid UTF-8 must stop the walker with a
    // clear error instead of a lossy-decode replacement that merges two
    // distinct names onto one display. The sibling `.ty` here is
    // canonically formatted so a wrong-outcome run can't be rescued by
    // a stray `--check` dirty-reason: the only reason exit code 1 can
    // land is the non-UTF-8 directory entry itself.
    use std::ffi::OsString;
    use std::io::ErrorKind;
    use std::os::unix::ffi::OsStringExt;
    let dir = Scratch::new("fmt-bad-name");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
    write(&a, CANONICAL);
    let raw_name = OsString::from_vec(vec![b'b', 0xFF, b'.', b't', b'y']);
    let mut bad = root.clone();
    bad.push(&raw_name);
    match std::fs::write(&bad, CANONICAL) {
        Ok(_) => {}
        Err(e)
            if matches!(e.kind(), ErrorKind::InvalidInput | ErrorKind::InvalidData)
                || e.raw_os_error() == Some(libc::EILSEQ) =>
        {
            // The filesystem forbids raw bytes outright (common on APFS
            // with normalisation-insensitive mounts). The failure mode
            // the test wants to exercise is simply unreachable here; a
            // no-op is the right outcome rather than a false red.
            return;
        }
        Err(e) => panic!("unexpected error creating non-UTF-8 file: {e}"),
    }
    let out = ended(&mut command(cc, &["fmt", "--check", utf8(&root)]));
    assert_eq!(
        out.code, 1,
        "non-UTF-8 dir entry must be rejected; stderr={}",
        out.stderr,
    );
    assert_eq!(
        out.stdout, "",
        "a rejected walk must not publish stdout output: {}",
        out.stdout,
    );
    assert!(
        out.stderr.contains("invalid UTF-8 in directory entry"),
        "stderr must name the UTF-8 problem: {}",
        out.stderr,
    );
}

pub(super) fn fmt_stdin_nul_is_rejected(cc: &Compiler) {
    // An interior NUL would blow up at the `ffi.rs` c_str boundary with
    // a panic:101 under the old code; the subcommand must refuse it at
    // the source-level with exit 1.
    let out = ended_stdin(&mut command(cc, &["fmt", "-"]), b"fn main() {}\n\0\n");
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert!(
        out.stderr.contains("NUL"),
        "stderr must name the NUL byte: {}",
        out.stderr,
    );
    // A **comment** carrying a literal NUL byte must also be refused:
    // the lexer would otherwise end the comment at the NUL silently.
    let mut comment_nul: Vec<u8> = Vec::new();
    comment_nul.extend_from_slice(b"# a");
    comment_nul.push(0);
    comment_nul.extend_from_slice(b"b\nfn main() {}\n");
    let out = ended_stdin(&mut command(cc, &["fmt", "-"]), &comment_nul);
    assert_eq!(
        out.code, 1,
        "a comment carrying a NUL must be refused; stderr={}",
        out.stderr,
    );
    // The *escape* `\0` inside a string literal is legal and must round
    // trip without touching the comment-NUL branch above.
    let escaped_nul = "fn f() -> str { return \"a\\0b\"; }\n";
    let out = ended_stdin(&mut command(cc, &["fmt", "-"]), escaped_nul.as_bytes());
    assert_eq!(
        out.code, 0,
        "a `\\0` escape in a string literal is legal; stderr={}",
        out.stderr,
    );
    assert_eq!(
        out.stdout, escaped_nul,
        "a canonical-escape payload must round-trip verbatim"
    );
}

pub(super) fn fmt_trailing_slash_on_regular_file_rejected(cc: &Compiler) {
    // `fmt a.ty/` asks for the file as a directory; inspect_path must
    // refuse rather than silently write the regular file.
    let dir = Scratch::new("fmt-trailing-slash");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
    write(&a, NEEDS_FORMAT);
    let mut as_dir = PathBuf::from(utf8(&a));
    as_dir.push("");
    let out = ended(&mut command(cc, &["fmt", utf8(&as_dir)]));
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert_eq!(read(&a), NEEDS_FORMAT, "the file must stay byte-for-byte");
}

pub(super) fn fmt_stdout_root_directory_rejected(cc: &Compiler) {
    // `fmt --stdout /` asks the subcommand to print a directory;
    // inspect_path classifies `/` as a directory and the subcommand
    // refuses with a usage error (exit 2).
    let out = ended(&mut command(cc, &["fmt", "--stdout", "/"]));
    assert_eq!(out.code, 2, "stderr: {}", out.stderr);
    assert!(
        out.stderr.contains("directory"),
        "stderr must explain: {}",
        out.stderr,
    );
}

pub(super) fn fmt_refuses_file_with_setuid_bit(cc: &Compiler) {
    // A file with `setuid`/`setgid`/`sticky` bits must never be rewritten
    // through the atomic replace: the new file would not carry the bit
    // and the rewrite would silently change program-level security.
    // Linux strips `setuid`/`setgid` on `chown` unless the caller is
    // CAP_FSETID, so we `chown` to the unprivileged user *first* and
    // only then stamp the bit. We stat-assert the bit actually survived
    // before running the child; if it did not we skip rather than issue
    // a false red.
    let dir = Scratch::new("fmt-sgid");
    let root = canon_root(&dir);
    let a = root.join("a.ty");
    write(&a, NEEDS_FORMAT);
    give_away(root.as_path());
    give_away(&a);
    // We stamp 0o4644 (setuid) first, then fall back to 0o2644 (setgid).
    // Under some mount options one shape goes through while the other is
    // stripped — accept either as proof of "the privileged bit is live".
    let mut target_mode: u32 = 0;
    for &mode in &[0o4644u32, 0o2644u32] {
        if std::fs::set_permissions(&a, PermissionsExt::from_mode(mode)).is_err() {
            continue;
        }
        let got = std::fs::metadata(&a).unwrap().mode() & 0o7777;
        if got == mode {
            target_mode = mode;
            break;
        }
    }
    if target_mode == 0 {
        return;
    }
    let mut c = command(cc, &["fmt", utf8(&a)]);
    unprivileged(&mut c);
    let out = ended(&mut c);
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert_eq!(
        out.stdout, "",
        "a refused setuid/setgid rewrite must not publish stdout output: {}",
        out.stdout,
    );
    assert!(
        out.stderr.contains("setuid/setgid/sticky"),
        "stderr must name the special permission bits: {}",
        out.stderr,
    );
    assert_eq!(read(&a), NEEDS_FORMAT, "setuid/setgid file must stay");
    let after = std::fs::metadata(&a).unwrap().mode() & 0o7777;
    assert_eq!(after, target_mode, "privileged mode bits must survive");
}

pub(super) fn fmt_succeeds_under_restrictive_umask(cc: &Compiler) {
    // `umask 0o200` masks off the owner write bit at creation time,
    // `0o400` masks off the owner read bit, and `0o600` masks off
    // both owner read and write bits. A careless rewrite would land
    // its staging file at `0o400`/`0o200`/`0o000` and then fail its
    // own `0o600`-expected private-period checks. The real primitive
    // tightens the fresh staging file to `0o600` through the write
    // fd *before* any pin or read happens, so under any of these
    // three masks the rewrite still publishes the canonical bytes
    // with the source's original `0o644` preserved.
    use std::os::unix::process::CommandExt;
    // Prove both PrivateRoot teardown branches once (positive +
    // impostor-identity) and the two InitGuard branches before the
    // umask loop runs the fixture against the real formatter.
    if is_root_here() {
        verify_private_root_impostor_survives_drop();
        verify_init_guard_behaviour();
    }
    for &mask in &[0o200u32, 0o400u32, 0o600u32] {
        // Private-until-ready ordering: `private` stays root-only
        // 0o700 for the whole setup. Build `work/` inside it, lay out
        // the leaf under that, and only hand over `work/` — `private`
        // itself keeps its original ownership so an impostor at that
        // path still has a root-owned ancestor it cannot touch.
        let private = PrivateRoot::new("fmt-umask");
        let work = private.path().join("work");
        std::fs::create_dir(&work).expect("mkdir work");
        let a = work.join("a.ty");
        write(&a, NEEDS_FORMAT);
        chmod(&a, 0o644);
        if is_root_here() {
            give_away(&a);
            give_away(&work);
            chmod(&work, 0o755);
            let priv_md = std::fs::metadata(private.path()).expect("stat private");
            // SAFETY: `geteuid` is always safe.
            let euid = unsafe { libc::geteuid() };
            assert_eq!(
                priv_md.uid(),
                euid,
                "umask 0o{mask:o}: private root must retain its owner",
            );
        }
        private.open_search();
        let mut c = command(cc, &["fmt", utf8(&a)]);
        if is_root_here() {
            unprivileged(&mut c);
        }
        let umask_mode: libc::mode_t = mask as libc::mode_t;
        // SAFETY: `umask` is async-signal-safe and only touches the
        // newly-forked child process.
        unsafe {
            c.pre_exec(move || {
                libc::umask(umask_mode);
                Ok(())
            });
        }
        let out = ended(&mut c);
        assert_eq!(
            out.code, 0,
            "umask 0o{mask:o}: restrictive umask must not defeat the rewrite: stderr {}",
            out.stderr,
        );
        assert_eq!(
            out.stdout, "",
            "umask 0o{mask:o}: stdout empty: {}",
            out.stdout
        );
        assert_eq!(
            out.stderr, "",
            "umask 0o{mask:o}: stderr empty: {}",
            out.stderr
        );
        assert_eq!(read(&a), CANONICAL, "umask 0o{mask:o}: file canonical");
        let got = std::fs::metadata(&a).unwrap().permissions().mode() & 0o7777;
        assert_eq!(
            got, 0o644,
            "umask 0o{mask:o}: source mode must still be 0o644",
        );
        for entry in std::fs::read_dir(&work).expect("read_dir work") {
            let entry = entry.expect("dir entry");
            assert!(
                !entry.file_name().to_string_lossy().starts_with(".ty-fmt-"),
                "umask 0o{mask:o}: no staging leftovers",
            );
        }
        private.cleanup().expect("cleanup umask private root");
    }
}

use std::os::unix::fs::MetadataExt;
