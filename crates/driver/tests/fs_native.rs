//! End-to-end driver integration tests for RFC-0017 PR B (driver filesystem
//! and environment primitives + `IoError.not_found()`, §4.8, §4.11 #2, §7 #4–#5):
//! `remove_dir_all` symlink safety (`"link"`, `"link/"`, `"link//"`, and nested
//! symlinks), `-wx` (`0300`) parent directory deletion, `remove_file` directory
//! error normalization (`is a directory` on Linux and macOS), `make_temp_dir`
//! `0700` permissions / `$TMPDIR` / `$TMPDIR="/"` / invalid UTF-8 `$TMPDIR` /
//! fallback `/tmp`, `canonicalize` symlink resolution, `current_exe`, mixed-target
//! wasm CLI diagnostics, and `check_binary_deps`.

mod common;

#[cfg(unix)]
use std::ffi::OsStr;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use typhoon_driver::{BuildOptions, Target, compile_path, compile_path_to_wasm, compile_source};

use common::proc::compile_native;
#[cfg(unix)]
use common::proc::{spawn_line_reader, spawn_with_default_signals};
use common::{Scratch, ensure_runtime_lib};

const HARD_TIMEOUT: Duration = Duration::from_secs(15);

#[cfg(unix)]
fn run_bin_os_env(
    bin: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    env_overrides: &[(&str, Option<&OsStr>)],
) -> (i32, String, String) {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    for &(k, v) in env_overrides {
        match v {
            Some(val) => {
                cmd.env(k, val);
            }
            None => {
                cmd.env_remove(k);
            }
        }
    }
    let mut child = spawn_with_default_signals(&mut cmd, None);
    let out_rx = spawn_line_reader(child.child.stdout.take().expect("piped stdout"));
    let err_rx = spawn_line_reader(child.child.stderr.take().expect("piped stderr"));
    let status = child.wait_within(HARD_TIMEOUT);
    let stdout: String = out_rx.into_iter().collect();
    let stderr: String = err_rx.into_iter().collect();
    (status.code().unwrap_or(-1), stdout, stderr)
}

#[cfg(unix)]
fn run_bin(bin: &Path, args: &[&str], cwd: Option<&Path>) -> (i32, String, String) {
    run_bin_os_env(bin, args, cwd, &[])
}

// -- 1. remove_dir_all symlink safety (top-level trailing slashes & nested) --

#[cfg(unix)]
#[test]
fn remove_dir_all_never_follows_symlinks_including_trailing_slashes() {
    let scratch = Scratch::new("fs-symlink-safety");
    let src = r#"
import std.env;
import std.fs;
import std.io;

fn main() -> Result<None, io.IoError> {
    let path = env.args()[0];
    fs.remove_dir_all(path)?;
    print("ok");
    return Ok(None);
}
"#;
    let bin = compile_native("rm_tree", src, scratch.path());
    let work = scratch.join("work");
    std::fs::create_dir(&work).expect("mkdir work");

    let target = work.join("target_dir");
    std::fs::create_dir(&target).expect("mkdir target");
    let sentinel = target.join("sentinel.txt");
    std::fs::write(&sentinel, "do not delete").expect("write sentinel");

    // Top-level symlink passed as "link", "link/", and "link//".
    for arg in ["link", "link/", "link//"] {
        let link_path = work.join("link");
        symlink(&target, &link_path).expect("create symlink");
        let (code, stdout, stderr) = run_bin(&bin, &[arg], Some(&work));
        assert_eq!(code, 0, "arg={arg:?} stderr={stderr}");
        assert_eq!(stdout, "ok\n", "arg={arg:?}");
        assert!(
            !link_path.exists() && link_path.symlink_metadata().is_err(),
            "symlink must be removed for arg={arg:?}"
        );
        assert!(
            sentinel.is_file(),
            "target sentinel must remain intact for arg={arg:?}"
        );
    }

    // Nested symlink to directory inside a tree passed to remove_dir_all.
    let tree = work.join("tree");
    std::fs::create_dir_all(tree.join("sub")).expect("mkdir tree/sub");
    std::fs::write(tree.join("sub/file.txt"), "bye").expect("write tree file");
    symlink(&target, tree.join("sub/nested_link")).expect("nested symlink");
    let (code, stdout, stderr) = run_bin(&bin, &["tree/"], Some(&work));
    assert_eq!(code, 0, "stderr={stderr}");
    assert_eq!(stdout, "ok\n");
    assert!(!tree.exists(), "tree must be removed");
    assert_eq!(
        std::fs::read_to_string(&sentinel).expect("sentinel readable"),
        "do not delete"
    );
}

// -- 2. remove_dir_all under write+search-only (-wx / 0300) parent -----------

#[cfg(unix)]
struct RestoreModeGuard {
    path: PathBuf,
    mode: u32,
}

#[cfg(unix)]
impl Drop for RestoreModeGuard {
    fn drop(&mut self) {
        let _ = std::fs::set_permissions(&self.path, std::fs::Permissions::from_mode(self.mode));
    }
}

#[cfg(unix)]
#[test]
fn remove_dir_all_succeeds_inside_wx_only_parent_dir() {
    // Root bypasses directory mode bits via CAP_DAC_OVERRIDE.
    // SAFETY: `geteuid()` has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let scratch = Scratch::new("fs-wx-parent");
    let src = r#"
import std.env;
import std.fs;
import std.io;

fn main() -> Result<None, io.IoError> {
    fs.remove_dir_all(env.args()[0])?;
    print("ok");
    return Ok(None);
}
"#;
    let bin = compile_native("rm_wx", src, scratch.path());
    let dropbox = scratch.join("dropbox");
    let child = dropbox.join("victim");
    std::fs::create_dir_all(child.join("inner")).expect("mkdir victim/inner");
    std::fs::write(child.join("inner/f.txt"), "data").expect("write inner file");
    std::fs::set_permissions(&dropbox, std::fs::Permissions::from_mode(0o300)).expect("chmod 0300");
    let _restore = RestoreModeGuard {
        path: dropbox.clone(),
        mode: 0o700,
    };

    let (code, stdout, stderr) = run_bin(&bin, &[child.to_str().unwrap()], None);
    drop(_restore);
    assert_eq!(code, 0, "stderr={stderr}");
    assert_eq!(stdout, "ok\n");
    assert!(
        !child.exists(),
        "victim dir must be removed under 0300 parent"
    );
}

// -- 2b. remove_dir_all on large flat + nested tree (RFC-0017 §7 #4(d)) ------

#[cfg(unix)]
#[test]
fn remove_dir_all_large_flat_and_nested_tree() {
    let scratch = Scratch::new("fs-large-tree");
    let src = r#"
import std.env;
import std.fs;
import std.io;

fn main() -> Result<None, io.IoError> {
    fs.remove_dir_all(env.args()[0])?;
    print("ok");
    return Ok(None);
}
"#;
    let bin = compile_native("rm_large", src, scratch.path());
    let sentinel_dir = scratch.join("sentinel_target");
    std::fs::create_dir(&sentinel_dir).expect("mkdir sentinel_target");
    let sentinel_file = sentinel_dir.join("keep.txt");
    std::fs::write(&sentinel_file, "intact").expect("write sentinel");

    let tree = scratch.join("large_tree");
    let flat = tree.join("flat");
    let nested = tree.join("nested");
    std::fs::create_dir_all(&flat).expect("mkdir flat");
    std::fs::create_dir_all(&nested).expect("mkdir nested");

    for i in 0..5000 {
        std::fs::File::create(flat.join(format!("f_{i:04}"))).expect("create flat file");
    }
    symlink(&sentinel_dir, flat.join("link_a")).expect("symlink flat link_a");
    symlink(&sentinel_dir, flat.join("link_b")).expect("symlink flat link_b");

    for d in 0..100 {
        let sub = nested.join(format!("d_{d:03}"));
        std::fs::create_dir(&sub).expect("mkdir sub");
        for j in 0..20 {
            std::fs::File::create(sub.join(format!("e_{j:02}"))).expect("create nested file");
        }
        if d % 25 == 0 {
            symlink(&sentinel_dir, sub.join("link_sub")).expect("symlink nested");
        }
    }

    let (code, stdout, stderr) = run_bin(&bin, &[tree.to_str().unwrap()], None);
    assert_eq!(code, 0, "stderr={stderr}");
    assert_eq!(stdout, "ok\n");
    assert!(!tree.exists(), "large tree must be completely removed");
    assert_eq!(
        std::fs::read_to_string(&sentinel_file).expect("sentinel readable"),
        "intact"
    );
}

// -- 3. remove_file on directory normalized to IsADirectory (Linux & macOS) --

#[cfg(unix)]
#[test]
fn remove_file_on_directory_reports_is_a_directory() {
    let scratch = Scratch::new("fs-rmfile-dir");
    let src = r#"
import std.env;
import std.fs;

fn main() {
    let r = fs.remove_file(env.args()[0]);
    if r is Err {
        print(r.message());
        print(r.not_found());
    } else {
        print("UNEXPECTED_OK");
    }
}
"#;
    let bin = compile_native("rmfile_dir", src, scratch.path());
    let dir = scratch.join("a_dir");
    std::fs::create_dir(&dir).expect("mkdir a_dir");
    let dir_str = dir.to_str().unwrap();

    let (code, stdout, stderr) = run_bin(&bin, &[dir_str], None);
    assert_eq!(code, 0, "stderr={stderr}");
    assert_eq!(stdout, format!("remove {dir_str}: is a directory\nFalse\n"));
    assert!(dir.is_dir(), "directory must not be removed by remove_file");
}

// -- 4. make_temp_dir mode 0700, $TMPDIR, "/", invalid UTF-8, and /tmp -------

const MKTEMP_SRC: &str = r#"
import std.env;
import std.fs;

fn main() {
    let r = fs.make_temp_dir(env.args()[0]);
    if r is Ok {
        print("OK:" + r);
    } else {
        print("ERR:" + r.message());
    }
}
"#;

#[cfg(unix)]
#[test]
fn make_temp_dir_mode_0700_and_custom_tmpdir() {
    let scratch = Scratch::new("fs-mktemp-custom");
    let bin = compile_native("mktemp_custom", MKTEMP_SRC, scratch.path());

    // Respects $TMPDIR (including trailing slashes) and enforces mode 0700.
    let custom_tmp = scratch.join("custom_tmp");
    std::fs::create_dir(&custom_tmp).expect("mkdir custom_tmp");
    let with_slashes = format!("{}///", custom_tmp.display());
    let (code, stdout, stderr) = run_bin_os_env(
        &bin,
        &["ty-test-"],
        None,
        &[("TMPDIR", Some(OsStr::new(&with_slashes)))],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    let created = stdout.trim().strip_prefix("OK:").expect("expected OK");
    assert!(
        created.starts_with(&format!("{}/ty-test-", custom_tmp.display())),
        "unexpected path: {created}"
    );
    assert!(
        !created.contains("//"),
        "must not contain double slash: {created}"
    );
    let mode = std::fs::metadata(created)
        .expect("stat temp dir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o700, "temp dir mode must be 0700, got {mode:o}");
    std::fs::remove_dir(created).expect("cleanup temp dir");

    // $TMPDIR="/" builds "/<prefix>XXXXXX" without "//" (fails non-root with subject "/").
    // SAFETY: `geteuid()` has no preconditions.
    if unsafe { libc::geteuid() } != 0 {
        let (code, stdout, stderr) = run_bin_os_env(
            &bin,
            &["ty-root-"],
            None,
            &[("TMPDIR", Some(OsStr::new("/")))],
        );
        assert_eq!(code, 0, "stderr={stderr}");
        assert!(
            stdout.starts_with("ERR:make_temp_dir /: "),
            "expected root subject without double slash, got: {stdout}"
        );
    }
}

#[cfg(unix)]
#[test]
fn make_temp_dir_invalid_utf8_and_fallback_tmpdir() {
    let scratch = Scratch::new("fs-mktemp-edge");
    let bin = compile_native("mktemp_edge", MKTEMP_SRC, scratch.path());

    // Invalid UTF-8 $TMPDIR returns InvalidUtf8 and creates zero directory on disk.
    // Linux allows creating a non-UTF-8 directory to prove `mkdtemp` was never
    // called; macOS APFS rejects non-UTF-8 directory names, so tolerate EILSEQ.
    let mut bad_bytes = scratch.path().as_os_str().as_bytes().to_vec();
    bad_bytes.extend_from_slice(b"/bad_\xff_tmp");
    let bad_dir = std::path::PathBuf::from(OsStr::from_bytes(&bad_bytes));
    let created_bad_dir = std::fs::create_dir(&bad_dir).is_ok();
    let (code, stdout, stderr) = run_bin_os_env(
        &bin,
        &["p-"],
        None,
        &[("TMPDIR", Some(bad_dir.as_os_str()))],
    );
    assert_eq!(code, 0, "stderr={stderr}");
    assert_eq!(stdout, "ERR:make_temp_dir p-: invalid UTF-8\n");
    if created_bad_dir {
        let remaining: Vec<_> = std::fs::read_dir(&bad_dir).expect("read bad_dir").collect();
        assert!(
            remaining.is_empty(),
            "invalid UTF-8 TMPDIR must leave zero dirs"
        );
    }

    // Unset $TMPDIR falls back to /tmp with mode 0700.
    let (code, stdout, stderr) = run_bin_os_env(&bin, &["ty-fallback-"], None, &[("TMPDIR", None)]);
    assert_eq!(code, 0, "stderr={stderr}");
    let fallback_path = stdout.trim().strip_prefix("OK:").expect("expected OK");
    assert!(
        fallback_path.starts_with("/tmp/ty-fallback-"),
        "expected /tmp fallback, got: {fallback_path}"
    );
    let fb_mode = std::fs::metadata(fallback_path)
        .expect("stat fallback dir")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(fb_mode, 0o700);
    std::fs::remove_dir(fallback_path).expect("cleanup fallback dir");
}

// -- 5. canonicalize symlinks & env.current_exe ------------------------------

#[cfg(unix)]
#[test]
fn canonicalize_symlinks_and_current_exe_match_os() {
    let scratch = Scratch::new("fs-canon-exe");
    let src = r#"
import std.env;
import std.fs;
import std.io;

fn main() -> Result<None, io.IoError> {
    let c1 = fs.canonicalize(env.args()[0])?;
    let c2 = fs.canonicalize(env.args()[1])?;
    let exe = env.current_exe()?;
    print(c1 == c2);
    print(exe);
    return Ok(None);
}
"#;
    let bin = compile_native("canon_exe", src, scratch.path());
    let real_file = scratch.join("real.c");
    std::fs::write(&real_file, "int x = 1;\n").expect("write real.c");
    let link_file = scratch.join("alias.c");
    symlink(&real_file, &link_file).expect("symlink alias.c");

    let (code, stdout, stderr) = run_bin(
        &bin,
        &[real_file.to_str().unwrap(), link_file.to_str().unwrap()],
        None,
    );
    assert_eq!(code, 0, "stderr={stderr}");
    let mut lines = stdout.lines();
    assert_eq!(lines.next(), Some("True"));
    let reported_exe = lines.next().expect("exe line");
    let expected_exe = std::fs::canonicalize(&bin).expect("canonicalize bin");
    assert_eq!(Path::new(reported_exe), expected_exe.as_path());
}

// -- 6. Mixed-target wasm CLI diagnostics & check_binary_deps ----------------

#[test]
fn wasm_cli_diagnostics_for_native_fs_and_env_keep_portable_items() {
    let scratch = Scratch::new("fs-env-wasm-diag");

    // Portable std.fs, std.env, and IoError.not_found() compile to wasm.
    let portable = scratch.join("portable.ty");
    std::fs::write(
        &portable,
        "\
import std.env;
import std.fs;

fn main() {
    let _ = env.get(\"HOME\");
    let r = fs.read_text(\"missing.txt\");
    if r is Err {
        print(r.not_found());
    }
}
",
    )
    .expect("write portable.ty");
    let wasm = compile_path_to_wasm(&portable).expect("portable fs/env/not_found compiles to wasm");
    assert_eq!(&wasm[..4], b"\0asm");

    // Native-only std.fs fails with std.fs-specific CLI help.
    let fs_file = scratch.join("fs_native.ty");
    std::fs::write(
        &fs_file,
        "import std.fs;\n\nfn main() {\n    let _ = fs.canonicalize(\".\");\n}\n",
    )
    .expect("write fs_native.ty");
    let fs_err = compile_path(
        &fs_file,
        &BuildOptions {
            target: Target::Wasm,
            ..BuildOptions::default()
        },
    )
    .expect_err("fs.canonicalize must fail on wasm");
    let fs_rendered = fs_err.to_string();
    assert!(
        fs_rendered.contains("`fs.canonicalize` is only available on the native target")
            && fs_rendered.contains(
                "this `std.fs` function is only available on the native target; build a native binary with `typhoon build"
            ),
        "got:\n{fs_rendered}"
    );

    // Native-only std.env fails with std.env-specific CLI help.
    let env_file = scratch.join("env_native.ty");
    std::fs::write(
        &env_file,
        "import std.env;\n\nfn main() {\n    let _ = env.current_exe();\n}\n",
    )
    .expect("write env_native.ty");
    let env_err = compile_path(
        &env_file,
        &BuildOptions {
            target: Target::Wasm,
            ..BuildOptions::default()
        },
    )
    .expect_err("env.current_exe must fail on wasm");
    let env_rendered = env_err.to_string();
    assert!(
        env_rendered.contains("`env.current_exe` is only available on the native target")
            && env_rendered.contains(
                "this `std.env` function is only available on the native target; build a native binary with `typhoon build"
            ),
        "got:\n{env_rendered}"
    );
}

#[cfg(unix)]
#[test]
fn fs_native_binary_has_no_extra_dynamic_dependencies() {
    ensure_runtime_lib();
    let scratch = Scratch::new("fs-native-deps");
    let src = r#"
import std.env;
import std.fs;
import std.io;

fn main() -> Result<None, io.IoError> {
    let tmp = fs.make_temp_dir("ty-deps-")?;
    fs.create_dir_all(tmp + "/sub")?;
    let f = tmp + "/sub/a.txt";
    fs.write_text(f, "ok")?;
    let _ = fs.canonicalize(f)?;
    fs.remove_file(f)?;
    fs.remove_dir_all(tmp)?;
    let _ = env.current_exe()?;
    let missing = fs.read_text("/no/such/path/xyz");
    if missing is Err {
        print(missing.not_found());
    }
    return Ok(None);
}
"#;
    let artifact = compile_source(
        "fs_native_deps.ty",
        src,
        &BuildOptions {
            output: Some(scratch.join("fs_native_deps")),
            ..BuildOptions::default()
        },
    )
    .expect("fs/env native binary must satisfy check_binary_deps allowlist");
    assert!(artifact.binary().is_file());
}
