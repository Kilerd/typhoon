//! End-to-end driver integration tests for RFC-0017 PR A (`std.process`
//! synchronous subprocess execution, §4.11 #2 & §7 #3–#4):
//! 1 MiB stdin/stdout/stderr deadlock stress, `SIGPIPE` restoration, known-fd
//! `FD_CLOEXEC` hygiene, pre-spawn stdout flush, `EPIPE` on `stdin`, `status()`
//! `SIGINT` guard (`SIG_DFL`, `SIG_IGN`, `signal.catch_shutdown()`), `PATH`
//! isolation / unset `PATH` / `ENOEXEC` / `000`-mode `PATH` dir, wasm CLI
//! diagnostics for mixed-target `std.process`, and `check_binary_deps`.

mod common;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use typhoon_driver::{BuildOptions, Target, compile_path, compile_path_to_wasm, compile_source};

use common::proc::compile_native;
#[cfg(unix)]
use common::proc::{KillOnDrop, recv_line, spawn_line_reader, spawn_with_default_signals};
use common::{Scratch, ensure_runtime_lib};

const HARD_TIMEOUT: Duration = Duration::from_secs(15);

#[cfg(unix)]
fn run_bin(
    bin: &Path,
    args: &[&str],
    env_overrides: &[(&str, Option<&str>)],
) -> (i32, String, String) {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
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

// -- 1. Deadlock stress: >= 1 MiB simultaneous stdin / stdout / stderr ------

#[cfg(unix)]
#[test]
fn deadlock_stress_1mib_stdin_stdout_stderr() {
    let scratch = Scratch::new("proc-deadlock");
    // Streaming child: reads 4 KiB chunks from stdin and writes each chunk
    // immediately to both stdout and stderr before reading the next chunk,
    // forcing true concurrent 3-way pipe multiplexing over >16x OS pipe buffers.
    let helper_c = scratch.join("stream_both.c");
    std::fs::write(
        &helper_c,
        r#"
#include <errno.h>
#include <unistd.h>
static int write_all(int fd, const char *buf, ssize_t len) {
    ssize_t off = 0;
    while (off < len) {
        ssize_t n = write(fd, buf + off, (size_t)(len - off));
        if (n < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        off += n;
    }
    return 0;
}
int main(void) {
    char buf[4096];
    for (;;) {
        ssize_t n = read(0, buf, sizeof(buf));
        if (n == 0) return 0;
        if (n < 0) {
            if (errno == EINTR) continue;
            return 1;
        }
        if (write_all(1, buf, n) != 0) return 2;
        if (write_all(2, buf, n) != 0) return 3;
    }
}
"#,
    )
    .expect("write stream_both.c");
    let helper_bin = scratch.join("stream_both");
    let clang = std::env::var("TYPHOON_CLANG").unwrap_or_else(|_| "clang".to_string());
    let cc = Command::new(clang)
        .args([
            helper_c.to_str().unwrap(),
            "-o",
            helper_bin.to_str().unwrap(),
        ])
        .status()
        .expect("compile stream_both.c");
    assert!(cc.success(), "clang failed to compile stream_both.c");

    let parent_src = r#"
import std.env;
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    let helper = env.args()[0];
    let chunk = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let mut payload = b"";
    let mut i = 0;
    while i < 16384 {
        payload.extend(chunk);
        i += 1;
    }
    let out = process.command(helper).stdin(payload).output()?;
    let so = out.stdout();
    let se = out.stderr();
    print(out.status().success(), len(so), len(se), so == payload, se == payload);
    return Ok(None);
}
"#;
    let parent_bin = compile_native("stress_parent", parent_src, scratch.path());
    let helper_str = helper_bin.to_str().expect("utf8 path");
    let (code, stdout, stderr) = run_bin(&parent_bin, &[helper_str], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "True 1048576 1048576 True True\n");
}

// -- 2. SIGPIPE restored to SIG_DFL in spawned children ---------------------

#[cfg(unix)]
#[test]
fn sigpipe_restored_in_child() {
    let scratch = Scratch::new("proc-sigpipe");
    // Child writes repeatedly to a closed pipe via a tiny C helper (guaranteed
    // to deliver SIGPIPE immediately if SIGPIPE == SIG_DFL).
    let writer_c = scratch.join("pipe_writer.c");
    std::fs::write(
        &writer_c,
        r#"
#include <unistd.h>
int main(void) {
    int fds[2];
    if (pipe(fds) != 0) return 99;
    close(fds[0]);
    char c = 'x';
    ssize_t n = write(fds[1], &c, 1);
    return n < 0 ? 42 : 43;
}
"#,
    )
    .expect("write C helper");
    let writer_bin = scratch.join("pipe_writer");
    let clang = std::env::var("TYPHOON_CLANG").unwrap_or_else(|_| "clang".to_string());
    let cc = Command::new(clang)
        .args([
            writer_c.to_str().unwrap(),
            "-o",
            writer_bin.to_str().unwrap(),
        ])
        .status()
        .expect("compile C helper");
    assert!(cc.success(), "clang failed to compile pipe_writer.c");

    let parent_src = r#"
import std.env;
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    let bin = env.args()[0];
    let out = process.command(bin).output()?;
    let st = out.status();
    print(st.success(), st.code(), st.signal(), st.exit_code());
    return Ok(None);
}
"#;
    let parent_bin = compile_native("sigpipe_parent", parent_src, scratch.path());
    let (code, stdout, stderr) = run_bin(&parent_bin, &[writer_bin.to_str().unwrap()], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let sigpipe = libc::SIGPIPE;
    assert_eq!(
        stdout,
        format!("False None {sigpipe} {}\n", 128 + sigpipe),
        "child must die by SIGPIPE (not ignore it)"
    );
}

// -- 3. FD hygiene: known runtime fd is not inherited by child --------------

#[cfg(unix)]
#[test]
fn runtime_fd_not_inherited_by_child() {
    let scratch = Scratch::new("proc-fd-hygiene");
    let probe_c = scratch.join("fd_probe.c");
    std::fs::write(
        &probe_c,
        r#"
#include <errno.h>
#include <fcntl.h>
#include <unistd.h>

int probe_peek_next_fd(void) {
    int fd = dup(0);
    if (fd >= 0) close(fd);
    return fd;
}

int probe_fd_is_open(int fd) {
    return fcntl(fd, F_GETFD) >= 0 ? 1 : 0;
}
"#,
    )
    .expect("write fd_probe.c");

    let main_ty = scratch.join("main.ty");
    std::fs::write(
        &main_ty,
        r#"
import std.io;
import std.net;
import std.process;

@link("fd_probe.c")
extern probe {
    fn probe_peek_next_fd() -> c_int;
    fn probe_fd_is_open(fd: c_int) -> c_int;
}

fn main() -> Result<None, io.IoError> {
    let expected_fd = probe.probe_peek_next_fd();
    let ln = net.listen("127.0.0.1:0")?;
    let parent_open = probe.probe_fd_is_open(expected_fd);
    let out = process.command("/bin/sh")
        .args(["-c", f"if (exec 9>&{expected_fd}) 2>/dev/null; then printf OPEN; else printf CLOSED; fi"])
        .output()?;
    ln.close();
    print(parent_open, out.status().success(), out.stdout().decode_lossy());
    return Ok(None);
}
"#,
    )
    .expect("write main.ty");

    ensure_runtime_lib();
    let artifact = compile_path(
        &main_ty,
        &BuildOptions {
            output: Some(scratch.join("fd_hygiene")),
            ..BuildOptions::default()
        },
    )
    .expect("compile fd_hygiene");
    let (code, stdout, stderr) = run_bin(artifact.binary(), &[], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "1 True CLOSED\n");
}

// -- 4. Pre-spawn stdout flush before status() ------------------------------

#[cfg(unix)]
#[test]
fn pre_spawn_stdout_flushed_before_status_child() {
    let scratch = Scratch::new("proc-flush");
    let src = r#"
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    print("BEFORE");
    let st = process.command("/bin/sh").args(["-c", "printf 'AFTER\\n'"]).status()?;
    print(st.exit_code());
    return Ok(None);
}
"#;
    let bin = compile_native("flush_test", src, scratch.path());
    let (code, stdout, stderr) = run_bin(&bin, &[], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "BEFORE\nAFTER\n0\n");
}

// -- 5. EPIPE on stdin returns Ok(Output) with stderr intact ----------------

#[cfg(unix)]
#[test]
fn epipe_on_stdin_returns_ok_with_child_stderr() {
    let scratch = Scratch::new("proc-epipe");
    let src = r#"
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    let chunk = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let mut big = b"";
    let mut i = 0;
    while i < 16384 {
        big.extend(chunk);
        i += 1;
    }
    let out = process.command("/bin/sh")
        .args(["-c", "printf 'early-diag' >&2; exit 7"])
        .stdin(big)
        .output()?;
    print(out.status().code(), out.stderr().decode_lossy());
    return Ok(None);
}
"#;
    let bin = compile_native("epipe_test", src, scratch.path());
    let (code, stdout, stderr) = run_bin(&bin, &[], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "7 early-diag\n");
}

// -- 6. status() SIGINT guard: SIG_DFL, SIG_IGN, and catch_shutdown() -------

#[cfg(unix)]
fn spawn_pgrp_sigint_dfl(bin: &Path) -> KillOnDrop {
    let mut cmd = Command::new(bin);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    // SAFETY: `pre_exec` calls only async-signal-safe `libc::signal`.
    unsafe {
        cmd.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            Ok(())
        });
    }
    KillOnDrop::new_pgrp(cmd.spawn().expect("spawn pgrp child"), false)
}

#[cfg(unix)]
#[test]
fn status_sigint_guard_dfl() {
    let scratch = Scratch::new("proc-sigint-dfl");
    let dfl_src = r#"
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    let st = process.command("/bin/sh")
        .args(["-c", "printf 'READY\\n'; sleep 10"])
        .status()?;
    print("DONE", st.code(), st.signal(), st.exit_code());
    return Ok(None);
}
"#;
    let dfl_bin = compile_native("sigint_dfl", dfl_src, scratch.path());
    let mut child = spawn_pgrp_sigint_dfl(&dfl_bin);
    let out_rx = spawn_line_reader(child.child.stdout.take().expect("stdout"));
    assert_eq!(recv_line(&out_rx, HARD_TIMEOUT, "READY"), "READY\n");
    let neg_pgid = -(child.child.id() as libc::pid_t);
    // SAFETY: `neg_pgid` is the child's own process group created via `process_group(0)`.
    assert_eq!(unsafe { libc::kill(neg_pgid, libc::SIGINT) }, 0);
    let done = recv_line(&out_rx, HARD_TIMEOUT, "DONE");
    let st = child.wait_within(HARD_TIMEOUT);
    assert!(st.success(), "parent must survive SIGINT and exit 0");
    assert_eq!(
        done,
        format!("DONE None {} {}\n", libc::SIGINT, 128 + libc::SIGINT)
    );
}

#[cfg(unix)]
#[test]
fn status_sigint_guard_ign() {
    let scratch = Scratch::new("proc-sigint-ign");
    let ign_src = r#"
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    let st = process.command("/bin/sh")
        .args(["-c", "kill -INT $$; printf 'SURVIVED\\n'"])
        .status()?;
    print("IGN", st.code());
    return Ok(None);
}
"#;
    let ign_bin = compile_native("sigint_ign", ign_src, scratch.path());
    let mut ign_cmd = Command::new(&ign_bin);
    ign_cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: `pre_exec` calls only async-signal-safe `libc::signal`.
    unsafe {
        ign_cmd.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_IGN);
            Ok(())
        });
    }
    let mut ign_child = KillOnDrop::new(ign_cmd.spawn().expect("spawn sigint_ign"));
    let ign_rx = spawn_line_reader(ign_child.child.stdout.take().expect("stdout"));
    let ign_st = ign_child.wait_within(HARD_TIMEOUT);
    assert!(ign_st.success());
    let ign_out: String = ign_rx.into_iter().collect();
    assert_eq!(ign_out, "SURVIVED\nIGN 0\n");
}

#[cfg(unix)]
#[test]
fn status_sigint_guard_catch_shutdown() {
    let scratch = Scratch::new("proc-sigint-catch");
    let catch_src = r#"
import std.io;
import std.process;
import std.signal;

fn main() -> Result<None, io.IoError> {
    signal.catch_shutdown();
    let st = process.command("/bin/sh")
        .args(["-c", "printf 'READY\\n'; sleep 10"])
        .status()?;
    print("CATCH", signal.shutdown_requested(), st.signal(), st.exit_code());
    return Ok(None);
}
"#;
    let catch_bin = compile_native("sigint_catch", catch_src, scratch.path());
    let mut catch_child = spawn_pgrp_sigint_dfl(&catch_bin);
    let catch_rx = spawn_line_reader(catch_child.child.stdout.take().expect("stdout"));
    assert_eq!(recv_line(&catch_rx, HARD_TIMEOUT, "READY"), "READY\n");
    let neg_pgid = -(catch_child.child.id() as libc::pid_t);
    // SAFETY: `neg_pgid` is the child's own process group.
    assert_eq!(unsafe { libc::kill(neg_pgid, libc::SIGINT) }, 0);
    let line = recv_line(&catch_rx, HARD_TIMEOUT, "CATCH");
    let catch_st = catch_child.wait_within(HARD_TIMEOUT);
    assert!(catch_st.success());
    assert_eq!(
        line,
        format!("CATCH True {} {}\n", libc::SIGINT, 128 + libc::SIGINT)
    );
}

// -- 7. PATH isolation, unset PATH, ENOEXEC, and 000 PATH directory ---------

#[cfg(unix)]
#[test]
fn path_isolation_and_unset_path() {
    let scratch = Scratch::new("proc-path-iso");
    let bin_dir = scratch.join("bin");
    std::fs::create_dir(&bin_dir).expect("mkdir bin");
    let tool_src = r#"
import std.env;

fn main() {
    print(env.get("PATH"), env.get("PARENT_TAG"));
}
"#;
    let _tool = compile_native("ty_probe_tool", tool_src, &bin_dir);

    let src = r#"
import std.env;
import std.process;

fn main() {
    let mode = env.args()[0];
    if mode == "override" {
        let o1 = process.command("ty_probe_tool").env("PATH", "/child-only").output();
        if o1 is Ok {
            print("o1", o1.stdout().decode_lossy().strip());
        } else {
            print("o1-err", o1.message());
        }
        let o2 = process.command("ty_probe_tool").env_clear().output();
        if o2 is Ok {
            print("o2", o2.stdout().decode_lossy().strip());
        } else {
            print("o2-err", o2.message());
        }
    } else {
        let o = process.command("sh").args(["-c", "printf 'UNSET_OK'"]).output();
        if o is Ok {
            print("unset", o.stdout().decode_lossy());
        } else {
            print("unset-err", o.message());
        }
    }
}
"#;
    let bin = compile_native("path_iso", src, scratch.path());
    let path_str = format!("{}:/bin:/usr/bin", bin_dir.display());
    let (code, stdout, stderr) = run_bin(
        &bin,
        &["override"],
        &[("PATH", Some(&path_str)), ("PARENT_TAG", Some("yes"))],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "o1 /child-only yes\no2 None None\n");

    let (code, stdout, stderr) = run_bin(&bin, &["unset"], &[("PATH", None)]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "unset UNSET_OK\n");
}

#[cfg(unix)]
const PATH_EDGE_SRC: &str = r#"
import std.env;
import std.process;

fn main() {
    let o = process.command(env.args()[0]).output();
    if o is Ok {
        print("ok", o.stdout().decode_lossy());
    } else {
        print("err", o.message());
    }
}
"#;

#[cfg(unix)]
#[test]
fn path_enoexec_direct_and_bare_name() {
    let scratch = Scratch::new("proc-path-enoexec");
    let bin_dir = scratch.join("bin");
    std::fs::create_dir(&bin_dir).expect("mkdir bin");
    let no_shebang = bin_dir.join("ty_no_shebang");
    std::fs::write(&no_shebang, "printf 'FALLBACK'\n").expect("write no_shebang");
    std::fs::set_permissions(&no_shebang, std::fs::Permissions::from_mode(0o755))
        .expect("chmod no_shebang");

    let bin = compile_native("path_enoexec", PATH_EDGE_SRC, scratch.path());
    let path_str = format!("{}:/bin:/usr/bin", bin_dir.display());

    // Direct path (contains '/', uses `posix_spawn`): ENOEXEC -> `other error` on both OSes.
    let (code, stdout, stderr) = run_bin(
        &bin,
        &[no_shebang.to_str().unwrap()],
        &[("PATH", Some(&path_str))],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(
        stdout.contains("err") && stdout.contains("other error"),
        "direct path without shebang must fail with ENOEXEC/other error, got: {stdout}"
    );

    // Bare name (no '/', uses `posix_spawnp`): Linux returns ENOEXEC (`other error`),
    // while macOS Darwin falls back to `/bin/sh` and executes the script (RFC-0017 §4.11 #3, §7 #3).
    let (code, stdout, stderr) = run_bin(&bin, &["ty_no_shebang"], &[("PATH", Some(&path_str))]);
    assert_eq!(code, 0, "stderr: {stderr}");
    #[cfg(target_os = "linux")]
    assert_eq!(stdout, "err run ty_no_shebang: other error\n");
    #[cfg(target_os = "macos")]
    assert_eq!(stdout, "ok FALLBACK\n");
}

#[cfg(unix)]
#[test]
fn path_unsearchable_dir_errno_parity() {
    // Root bypasses `000` directory permissions via `CAP_DAC_SEARCH`, so exact
    // `EACCES` vs `ENOENT` parity can only be asserted when running non-root.
    // SAFETY: `geteuid()` has no preconditions.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let scratch = Scratch::new("proc-path-000");
    let locked_dir = scratch.join("locked");
    std::fs::create_dir(&locked_dir).expect("mkdir locked");
    std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o000))
        .expect("chmod locked 000");

    let bin = compile_native("path_locked", PATH_EDGE_SRC, scratch.path());
    let locked_path = locked_dir.to_str().unwrap().to_string();
    let (code, stdout, stderr) = run_bin(
        &bin,
        &["nonexistent_probe_xyz"],
        &[("PATH", Some(&locked_path))],
    );
    let _ = std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o755));
    assert_eq!(code, 0, "stderr: {stderr}");
    // RFC-0017 §4.11 #3, §7 #3(d): glibc reports `EACCES`, macOS reports `ENOENT`.
    #[cfg(target_os = "linux")]
    assert_eq!(stdout, "err run nonexistent_probe_xyz: permission denied\n");
    #[cfg(target_os = "macos")]
    assert_eq!(stdout, "err run nonexistent_probe_xyz: not found\n");
}

// -- 8. Wasm CLI diagnostics, mixed-target portability, & binary deps -------

#[test]
fn wasm_cli_diagnostics_and_mixed_target_process_exit() {
    let scratch = Scratch::new("proc-wasm-diag");

    // `process.exit` stays portable on wasm.
    let portable = scratch.join("portable.ty");
    std::fs::write(
        &portable,
        "import std.process;\n\nfn main() {\n    process.exit(0);\n}\n",
    )
    .expect("write portable.ty");
    let wasm_bytes =
        compile_path_to_wasm(&portable).expect("process.exit must remain portable on wasm");
    assert_eq!(&wasm_bytes[..4], b"\0asm");

    // `process.command` fails with std.process-specific help.
    let call_file = scratch.join("call.ty");
    std::fs::write(
        &call_file,
        "import std.process;\n\nfn main() {\n    let _ = process.command(\"echo\");\n}\n",
    )
    .expect("write call.ty");
    let err = compile_path(
        &call_file,
        &BuildOptions {
            target: Target::Wasm,
            ..BuildOptions::default()
        },
    )
    .expect_err("process.command must fail on wasm");
    let rendered = err.to_string();
    assert!(
        rendered.contains("`process.command` is only available on the native target"),
        "got:\n{rendered}"
    );
    assert!(
        rendered.contains("subprocesses cannot be started in a WebAssembly program; build a native binary with `typhoon build"),
        "got:\n{rendered}"
    );

    // Dead type annotation + opaque method rejected on wasm with TypeRef label.
    let dead_file = scratch.join("dead.ty");
    std::fs::write(
        &dead_file,
        "import std.process;\n\nfn dead(c: process.Command) {\n    c.arg(\"x\");\n}\n\nfn main() {}\n",
    )
    .expect("write dead.ty");
    let dead_err =
        compile_path_to_wasm(&dead_file).expect_err("dead Command type must fail on wasm");
    let dead_rendered = dead_err.to_string();
    assert!(
        dead_rendered.contains("`process.Command` is only available on the native target"),
        "got:\n{dead_rendered}"
    );
    assert!(
        dead_rendered.contains("native-only standard library type"),
        "got:\n{dead_rendered}"
    );
    assert!(
        dead_rendered.contains("the program uses native-only items at 1 more place"),
        "got:\n{dead_rendered}"
    );
}

#[cfg(unix)]
#[test]
fn std_process_binary_has_no_extra_dynamic_dependencies() {
    ensure_runtime_lib();
    let scratch = Scratch::new("proc-deps");
    let src = r#"
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    let out = process.command("/bin/sh").args(["-c", "exit 0"]).output()?;
    print(out.status().success());
    return Ok(None);
}
"#;
    let artifact = compile_source(
        "proc_deps.ty",
        src,
        &BuildOptions {
            output: Some(scratch.join("proc_deps")),
            ..BuildOptions::default()
        },
    )
    .expect("std.process binary must satisfy check_binary_deps allowlist");
    assert!(artifact.binary().is_file());
}
